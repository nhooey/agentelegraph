---
state: implemented
needs: [rust-workspace]
touches: [src/core/]
observed-commit: 8922160
---

# Domain state machine

## Observed state

No domain types, session registry logic, or message state transitions exist in the repository.

## Desired state

- `src/core/` is pure Rust using `std` alone (Tier 1), with zero I/O, clock reads, random calls, or interior mutability.
- Algebraic data types (`SessionId`, `MessageId`, `ClientVendor`, `SessionRecord`, `MessageState`, `DomainError`) make invalid identifiers and illegal message transitions unrepresentable.
- Pure transition functions handle session registration/refresh (accepting caller-supplied or shell-generated IDs), peer listing with unread counts, message enqueueing, atomic batch delivery (`Pending` -> `Delivered`), and TTL/heartbeat expiration.
- Deterministic collections (`BTreeMap`, `BTreeSet`) keep peer listings and message ordering reproducible across runs.
- Unit tests and `proptest` property tests verify all invariants, including FIFO delivery order per target session, idempotent registration refresh, and TTL pruning without losing undelivered messages for active peers.

## Transition

- Define validated domain types and typed `DomainError` enum in `src/core/model.rs`.
- Implement pure state-transition functions for `register`, `list_sessions`, `send_message`, `drain_unread`, and `prune_expired` in `src/core/state.rs`.
- Add unit tests and `proptest` state-machine tests covering valid and invalid transitions.
