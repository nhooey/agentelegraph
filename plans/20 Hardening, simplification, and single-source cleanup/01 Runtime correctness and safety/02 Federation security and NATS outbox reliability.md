---
state: implemented
needs:
  - collapse-config-schema-and-multiplexer-contract
touches:
  - internal/natsfed/consumer.go
  - internal/natsfed/outbound.go
  - internal/natsfed/engine.go
  - internal/natsfed/natsfed_test.go
  - internal/natsfed/resilience_and_security_test.go
  - internal/broker/federation.go
  - internal/storage/store.go
  - internal/storage/bbolt/federation.go
  - internal/storage/bbolt_differential_actions_test.go
  - internal/storage/bbolt_differential_test.go
  - internal/storage/memory.go
  - internal/storage/storagetest/contract.go
observed-commit: d4dd0e8
---

# Federation security and NATS outbox reliability

## Observed state

`ApplyFederatedDeliveryReceipt` and `ApplyFederatedAck` never check whether `env.OriginNode` matches `existing.ToSession`'s remote node, permitting any peered node `C` to forge receipts or acks for `A -> B`.
In addition, `internal/broker/federation.go` strands `queued_for_peer` rows on publish failure so idempotent retries return `200 OK` without publishing and emits inaccurate CloudEvents `PreviousAckState` values, while `internal/natsfed/` races `seqToOutbound` insertion against fast peer acks, leaves delivered messages un-reclaimed in `FED_RELAY`, and flaps `metrics[peerID].connected` across dual consumers.

## Desired state

- When a federated delivery receipt or ack arrives from an `OriginNode` that does not match the mirrored message's remote recipient node, `internal/natsfed/consumer.go`, `internal/storage/bbolt/federation.go`, and `internal/storage/memory.go` reject it without mutating message state.
- When initial NATS outbox publishing fails in `internal/broker/federation.go`, subsequent idempotent retries re-attempt outbox dispatch rather than stranding `queued_for_peer`, and `ApplyFederatedAck` emits the true previous ack state in CloudEvents payloads.
- `internal/natsfed/outbound.go` registers `seqToOutbound` tracking atomically before fast peer ack advisories can observe the sequence, `FED_RELAY` reclaims delivered envelopes, and `metrics[peerID].connected` tracks active consumer reference counts without flapping.

### Check

- `go test -race ./internal/natsfed/... ./internal/storage/... ./internal/broker/...` passes cross-peer receipt/ack forgery rejection tests across `InMemoryStore`, `BboltStore`, and live NATS engines.
- Outbox retry test injects a transient publish failure and asserts an idempotent resend delivers to the peer, and relay/metric tests confirm `FED_RELAY` message reclamation and stable `connected` counts.

## Transition

1. Propagate `OriginNode` into the storage contract (`ApplyFederatedDeliveryReceiptInput` / `ApplyFederatedAckInput`) first so `InMemoryStore`, `BboltStore`, and `internal/natsfed/consumer.go` fail closed identically on mismatched recipient nodes.
2. Snapshot the pre-mutation `AckState` before applying the federated ack in `internal/broker/federation.go`, and distinguish persisted-but-unpublished `queued_for_peer` rows so idempotent resends re-publish on recovery.
3. Hold the outbound tracking lock across `seqToOutbound` registration before releasing JetStream publish acks in `internal/natsfed/outbound.go`, delete delivered `FED_RELAY` messages on confirmation, and track per-peer consumer counts rather than a single boolean in `internal/natsfed/engine.go`.
