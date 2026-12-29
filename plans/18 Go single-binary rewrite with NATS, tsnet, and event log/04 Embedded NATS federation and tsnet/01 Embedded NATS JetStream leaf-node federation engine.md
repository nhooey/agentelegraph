---
state: implemented
needs:
  - streamable-http-mcp-catalog-and-rest-endpoints
  - zero-coupling-sinks-replay-and-redaction-verification
touches:
  - config/go-extensions.yaml
  - config/go-extensions.schema.yaml
  - internal/config/
  - internal/natsfed/
  - internal/broker/
  - internal/server/
observed-commit: a30e16b
---

# Embedded NATS JetStream leaf-node federation engine

## Observed state

`src/broker/federation.rs`, `src/broker/federation_worker.rs`, and `src/client/federation.rs` implement multi-machine store-and-forward federation via custom SQLite `federation_outbox` polling, manual exponential-backoff workers, and HTTP `POST /federation/{ingest,pull,pull/ack}` routes.
No embedded `nats-server`, JetStream store-and-forward stream, or Leaf Node federation engine exists.

## Desired state

- `internal/natsfed/` embeds `github.com/nats-io/nats-server/v2/server` (`v2.15.4`) and connects locally via `nats.Connect("", nats.InProcessServer(ns))` (`github.com/nats-io/nats.go` `v1.56.0`), opening zero network ports and creating zero JetStream directories when both `federation.mode: disabled` and `event_log.sinks.nats.enabled: false`.
- When `federation.mode` is `peer` or `relay`, embedded `nats-server` runs with `JetStream: true`, `StoreDir` (`0o700` under the broker state directory), `JetStreamDomain: <node.id>`, and `LeafNodeOpts` (configurable `federation.nats.leaf_port`, default `7422`) with per-peer credentials derived from `secret_env`/`secret_file` and strict NATS subject-prefix permissions (`ag.fed.<peer_node>.>`, plus allow-listed `relay_for_nodes` exclusively for `trusted_relay: true` peers).
- Each remote peer under `federation.peers.<node>` accepts an optional explicit `leaf_url` (`nats://host:port` or `tls://host:port`, rejecting embedded credentials, query strings, and fragments); when `leaf_url` is omitted during coexistence, Go derives the LeafNode dial target deterministically from `federation.peers.<node>.url`'s hostname paired with `federation.nats.leaf_port`, while accepting Plan 17 HTTP-outbox tuning keys (`max_concurrent_peers`, `request_timeout_ms`, `initial_backoff_ms`, `max_backoff_ms`, `relay_pull_interval_seconds`) as inert coexistence fields (logging one startup warning when overridden from defaults).
- Outbound `session@node` sends persist the `queued_for_peer` mirror row in SQLite and publish a typed envelope to local JetStream stream `FED_OUT` (`ag.fed.<origin>.<target>.<kind>`) with `jetstream.WithMsgID("<origin_node>:<envelope_id>")`; pre-handoff local `revoke` atomically cancels the SQLite row and calls `stream.DeleteMsg` before peer/relay ack, while post-handoff `revoke` publishes a remote `revoke` tombstone.
- Relay nodes (`federation.mode: relay`) accept outbound peer Leaf Node connections and buffer cross-node envelopes in durable FileStorage stream `FED_RELAY` across strictly disjoint laptop sleep windows without writing into local `messages`; waking peers automatically reconnect their Leaf Node and drain buffered envelopes in `< 100 ms` with zero custom `/federation/pull` polling loops.
- Destination JetStream consumers validate `origin_node`, reject `_broker` senders and reserved `agentelegraph.*` metadata, enforce authoritative destination `policy.grants` fail-closed before touching SQLite or `wake_command`, commit idempotently by `UNIQUE(origin_node, envelope_id)`, `Msg.Ack()` on commit, `Msg.Term()` immediately (dead-lettering with zero retry loops) on permanent `403` denials, publish reverse `delivery_receipt` and `ack` envelopes back through `FED_OUT`, and expose read-only local `GET /federation/status` telemetry.

### Check

- `go test -race ./internal/natsfed/...` verifies single-host zero-port isolation, direct peer send/reply/wake/ack, partition pre-handoff local `revoke` (`DeleteMsg`), strictly disjoint sleep via `relay`, duplicate JetStream replay idempotency, crash/restart recovery across SQLite WAL + JetStream FileStorage, forged subject/`origin_node`/`_broker`/metadata rejection, and single-attempt `Msg.Term()` dead-lettering on `policy.grants` denial.
- `config/go-extensions.yaml` and `config/go-extensions.schema.yaml` validate cleanly with `federation.nats.*` (`leaf_port`, `store_dir`, `max_bytes`, `dup_window_seconds`) and optional `federation.peers.<node>.leaf_url` while keeping shared `config/{defaults,schema}.yaml` untouched so Rust `cargo test` stays green.

## Transition

1. Extend `config/go-extensions.yaml`, `config/go-extensions.schema.yaml`, and `internal/config/` with `federation.nats.*`, optional `federation.peers.<node>.leaf_url` (with deterministic fallback from `url` + `leaf_port`), and inert Plan 17 HTTP-outbox compatibility handling.
2. Implement `internal/natsfed/` embedded `nats-server` lifecycle (`InProcessServer`), per-peer `LeafNodeOpts` credential and subject-ACL builder, `FED_OUT`/`FED_RELAY` JetStream stream topology, consumer ingestion with anti-spoofing and `policy.grants`, reverse `delivery_receipt`/`ack` publishing, and `FED_OUT` `DeleteMsg` local revoke.
3. Wire `internal/natsfed/` into `BrokerService` and `internal/server.RunDaemon`, connect `eventlog`'s JetStream `AG_EVENTS` sink to the embedded server when configured, emit `federation.*` domain events, expose local read-only `GET /federation/status`, and add multi-node in-process Go integration tests.
