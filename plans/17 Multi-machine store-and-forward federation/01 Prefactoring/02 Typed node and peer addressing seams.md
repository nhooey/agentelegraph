---
state: implemented
touches:
  - Cargo.toml
  - src/core/model/ids.rs
  - src/core/model/mod.rs
  - src/core/model/tests.rs
  - src/core/mod.rs
observed-commit: 25a09db
---

# Typed node and peer addressing seams

## Observed state

`src/core/model/ids.rs` defines `SessionId`, `MessageId`, and `IdempotencyKey` with no typed `NodeId`, `PeerAddress`, or `EnvelopeId` representation, and `Cargo.toml` enables only the `"v4"` feature on `uuid` (`1.29.3`).

## Desired state

- `NodeId` validates DNS-label-compatible lowercase ASCII node identifiers (`1..=63` bytes, `[a-z0-9]` start/end, internal `-` allowed; forbidding `@`, `*`, `?`, whitespace, control chars, and `_broker`).
- `PeerAddress` represents local versus remote session addresses algebraically (`PeerAddress::Local(SessionId)` and `PeerAddress::Remote { session: SessionId, node: NodeId }`), parses `session` versus `session@node` deterministically, rejects malformed multi-`@`, empty-session, or empty-node addresses, and formats canonically as `session` or `session@node`.
- `EnvelopeId` wraps a validated RFC 9562 UUID (enabling `uuid`'s `"v7"` feature in `Cargo.toml` with zero additional crate downloads) with deterministic construction from `(TimestampMs, counter/random)` for unit and property tests.
- Single-host `SessionId` and `SendTarget` call sites remain behaviorally identical.

### Check

- Unit and `proptest` round-trip tests in `src/core/model/tests.rs` verify `NodeId`, `PeerAddress`, and `EnvelopeId` parsing, display, rejection of malformed inputs (`a@b@c`, `@node`, `session@`, `UPPER`, `_broker`), and serde round-trips.
- `cargo test` and `cargo clippy --all-targets` pass cleanly with zero changes to existing test assertions.

## Transition

1. Enable `"v7"` on the existing `uuid` dependency in `Cargo.toml`.
2. Add pure `NodeId`, `PeerAddress`, `EnvelopeId`, and corresponding `DomainError` variants in `src/core/model/ids.rs` and `src/core/model/mod.rs`, re-exporting them from `src/core/mod.rs`.
3. Add exhaustive boundary and `proptest` round-trip tests in `src/core/model/tests.rs`.
