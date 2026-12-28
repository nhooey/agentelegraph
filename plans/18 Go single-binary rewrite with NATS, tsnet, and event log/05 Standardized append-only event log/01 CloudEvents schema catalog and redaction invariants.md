---
state: implemented
needs:
  - go-module-nix-build-and-pure-domain-core
touches:
  - config/go-extensions.yaml
  - config/go-extensions.schema.yaml
  - schemas/events/v1/
  - assets.go
  - internal/config/
  - internal/eventlog/
observed-commit: a30e16b
---

# CloudEvents 1.0 schema catalog and redaction invariants

## Observed state

`agentelegraph` writes unstructured diagnostic logs to `stderr` via `tracing-subscriber` and mutates `broker.sqlite3` in place, emitting no structured append-only domain event log or versioned event payload schemas.

## Desired state

- `config/go-extensions.yaml`, `config/go-extensions.schema.yaml`, and `internal/config/` define `event_log:` (`enabled`, `include_body: false`, `durability: best_effort|sync_file`, `sinks.file.{enabled,path,max_size_mb,max_backups,max_age_days}`, `sinks.stdout.{enabled}`, and `sinks.nats.{enabled,stream,max_age_hours,max_bytes}`) with zero consumer-specific fields while keeping shared `config/{defaults,schema}.yaml` untouched for Rust coexistence.
- `internal/eventlog/` defines a dependency-free CloudEvents 1.0 envelope (`specversion: "1.0"`, UUIDv7 `id` via `github.com/google/uuid` `v1.6.0` with injectable clock/reader, RFC 3339 nanosecond UTC `time`, `source` URN `urn:agentelegraph:node:<node_id|local>`, versioned `type` prefixed `io.github.nhooey.agentelegraph.`, `subject`, `datacontenttype: "application/json"`, pinned `dataschema`, and immutable `data`) covering all 19 authoritative transitions:
  - **Session (4):** `session.registered.v1`, `session.superseded.v1`, `session.exited.v1`, `session.pruned.v1`.
  - **Message (4):** `message.sent.v1`, `message.delivered.v1`, `message.redelivered.v1`, `message.revoked.v1`.
  - **Ack (1):** `ack.updated.v1`.
  - **Alert (2):** `alert.unread_timeout.v1`, `alert.ack_expiry.v1`.
  - **Awareness (2):** `awareness.outbound_surfaced.v1`, `awareness.outbound_resolved.v1`.
  - **Policy (1):** `policy.denied.v1`.
  - **Federation (5):** `federation.enqueued.v1`, `federation.relayed.v1`, `federation.ingested.v1`, `federation.dead_lettered.v1`, `federation.peer_rejected.v1`.
- Standalone Draft 2020-12 JSON Schema files under `schemas/events/v1/*.schema.json` (embedded via `assets.go`) pin every event payload's `additionalProperties: false` structure and required fields, enforcing `body_bytes` + `body_sha256` when `include_body: false`, optional `body` only when `include_body: true`, non-disclosing `policy.denied` payloads, and total structural absence of secrets (`session_secret`, `admin_token`, peer tokens, NATS credentials, Tailscale auth keys).

### Check

- `go test -race ./internal/eventlog/...` compiles every schema under `schemas/events/v1/*.schema.json` with `github.com/santhosh-tekuri/jsonschema/v6` (`v6.0.3`), validates sample payloads for all 19 event types in both `include_body: false` and `include_body: true` modes, and rejects unknown fields or secret-bearing properties.

## Transition

1. Add `event_log:` defaults and Draft 2020-12 schema rules to `config/go-extensions.yaml`, `config/go-extensions.schema.yaml`, and `internal/config/`.
2. Author standalone Draft 2020-12 event payload schemas under `schemas/events/v1/` and embed them in `assets.go`.
3. Implement `internal/eventlog/` CloudEvents 1.0 envelope builders, `EventDispatcher` interface, deterministic UUIDv7/UTC timestamp injection, and body-redaction projection with full schema validation unit tests.
