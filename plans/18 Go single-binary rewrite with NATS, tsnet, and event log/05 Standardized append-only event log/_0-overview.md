---
state: implemented
needs:
  - cloudevents-schema-catalog-and-redaction-invariants
  - zero-coupling-sinks-replay-and-redaction-verification
---

# Standardized append-only event log

Emit every authoritative broker state transition as a self-describing, completely downstream-agnostic CloudEvents 1.0 JSON Lines (`NDJSON`) record carrying a globally unique UUIDv7 `id`, RFC 3339 nanosecond UTC `time`, versioned `type`, and pinned Draft 2020-12 `dataschema`, routed to zero-coupling sinks with structural secret exclusion and opt-in body redaction.

## Desired state

- Every authoritative state transition (`session.*`, `message.*`, `ack.*`, `alert.*`, `awareness.*`, `policy.denied`, `federation.*`) serializes to a valid CloudEvents 1.0 JSON object with `specversion: "1.0"`, time-ordered UUIDv7 `id`, explicit RFC 3339 nanosecond UTC `time`, node `source` URN, versioned `type`, entity `subject`, `datacontenttype: "application/json"`, pinned `dataschema`, and immutable typed `data` backed by tracked Draft 2020-12 schemas under `schemas/events/v1/*.schema.json`.
- `event_log.include_body: false` defaults to metadata-only (`body_bytes`, `body_sha256`), while `session_secret`, `admin_token`, bearer tokens, NATS credentials, and Tailscale auth keys are structurally excluded from every event struct and verified unreachable by canary tests.
- Zero-coupling sinks (`event_log.sinks.file` rotating `0o600` NDJSON, `event_log.sinks.stdout`, and `event_log.sinks.nats` local JetStream `AG_EVENTS` stream) operate independently with zero knowledge of any external downstream database, collector, or query engine.

### Check

- `go test -race ./internal/eventlog/...` validates every emitted event type against both the CloudEvents 1.0 specification and `schemas/events/v1/*.schema.json` (`santhosh-tekuri/jsonschema/v6`), verifies out-of-order replay idempotency by UUIDv7 `id` and `time`, enforces `0o700` parent directories and `0o600` file permissions before and after rotation, and confirms zero secret leakage under constructor-level secret-canary runs (with full end-to-end daemon secret-canary coverage verified in `dual-binary-black-box-wire-conformance-suite`).

## Scope boundaries

### Non-Goals

- Building any external database ingester, log shipper, query service, or consumer-specific transformation inside `agentelegraph`.

## Leaf split

- `01 CloudEvents schema catalog and redaction invariants.md`: `event_log:` config schema, CloudEvents 1.0 envelope & event-type registry, Draft 2020-12 `schemas/events/v1/*.schema.json`, and structural redaction/secret-exclusion invariants.
- `02 Zero-coupling sinks replay and redaction verification.md`: rotating `0o600` NDJSON file, `stdout`, and local JetStream `AG_EVENTS` sinks plus schema, idempotent replay, permission, and secret-canary tests.
