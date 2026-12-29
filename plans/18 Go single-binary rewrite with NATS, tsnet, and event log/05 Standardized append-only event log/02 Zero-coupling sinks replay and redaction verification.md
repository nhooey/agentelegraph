---
state: implemented
needs:
  - cloudevents-schema-catalog-and-redaction-invariants
touches:
  - internal/eventlog/
observed-commit: a30e16b
---

# Zero-coupling sinks replay and redaction verification

## Observed state

No append-only NDJSON sink, permission-safe log rotator, local JetStream event stream sink, or secret-canary event audit suite exists in the repository.

## Desired state

- `internal/eventlog/file_sink.go` implements a rotating NDJSON file sink creating parent directories with `0o700` and log files with `0o600` (tightening any looser pre-existing mode to `0o600` and preserving `0o600` across every size-based rotation and backup rename, avoiding `lumberjack.v2`'s `0o755` `MkdirAll` and loose-mode preservation), supporting both bounded non-blocking `best_effort` dispatch and synchronous `sync_file` flush durability.
- `internal/eventlog/stdout_sink.go` emits single-line NDJSON CloudEvents 1.0 records cleanly without interleaving diagnostic logs, and `internal/eventlog/nats_sink.go` publishes each serialized CloudEvent to local embedded JetStream stream `AG_EVENTS` (`ag.events.<node>.<category>.<action>.v1`) using `jetstream.WithMsgID(event.ID)` and bounded retention (`max_age`, `max_bytes`).
- Out-of-order replay verification proves combining NDJSON streams from multiple independently sleeping nodes deduplicates strictly by UUIDv7 `id` and reconstructs identical bitemporal timelines using explicit `time` (RFC 3339 nanosecond UTC) without broker-side consumer state.
- Constructor-level secret-canary verification builds all 19 domain event types from inputs carrying sentinel secrets in adjacent credential/config fields and asserts zero sentinel bytes appear in any emitted NDJSON line across all three sinks (full end-to-end daemon secret-canary coverage across live broker, federation, and `tsnet` operations executes in `dual-binary-black-box-wire-conformance-suite`).

### Check

- `go test -race ./internal/eventlog/...` passes file-mode (`0o700`/`0o600`) creation, loose-mode tightening, and post-rotation checks, `stdout` framing checks, in-process embedded JetStream `AG_EVENTS` publish/dedup checks, out-of-order multi-node replay deduplication checks, and constructor-level secret-canary zero-leakage assertions.

## Transition

1. Implement the `0o700`/`0o600` rotating NDJSON file sink, `stdout` sink, and `jetstream.JetStream` `AG_EVENTS` sink behind a shared `Sink` fan-out dispatcher with bounded non-blocking backpressure and graceful shutdown drain.
2. Add end-to-end `internal/eventlog/` validation tests asserting every emitted NDJSON line parses cleanly and passes `schemas/events/v1/*.schema.json` validation.
3. Add multi-node out-of-order UUIDv7+timestamp replay tests and constructor-level secret-canary tests spanning all 19 event types and all three sinks.
