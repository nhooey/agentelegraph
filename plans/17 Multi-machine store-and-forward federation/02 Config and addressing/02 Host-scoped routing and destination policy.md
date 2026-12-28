---
state: implemented
needs:
  - node-identity-and-federation-config-schema
  - migration-0017-outbox-and-envelope-parity
touches:
  - src/core/filter.rs
  - src/core/policy.rs
  - src/core/model/session.rs
  - src/broker/register.rs
  - src/broker/send.rs
  - src/broker/tests/policy.rs
  - src/broker/tests/send.rs
observed-commit: 25a09db
---

# Host-scoped routing and destination policy

## Observed state

`resolve_send_target` (`src/core/filter.rs`) treats every `to_session` string as a flat local `SessionId`, local `register` permits `@` inside local session IDs, and `BrokerService::send_single_message` (`src/broker/send.rs`) always requires `to_session` to exist in the local `sessions` table.

## Desired state

- When federation is enabled (`node.id` set), local `register` rejects `@` in local session IDs so bare names remain unambiguously local and `session@node` unambiguously denotes a remote peer address; single-host mode (`federation.mode: disabled`) retains 100% backward compatibility.
- `send` resolves `to_session` via `PeerAddress`: bare `session` and `session@<local-node>` route through the local inbox path, while `session@<remote-node>` validates that `<remote-node>` has a configured direct peer or `via`/`default_relay` route, evaluates local sender `policy.grants` when enforced, and atomically enqueues into the local `messages` mirror plus `federation_outbox` (`state: "queued_for_peer"`).
- `to_filter` remains explicitly local-only in MVP and rejects `@` node qualifiers in `sessions.session_id` with a clear diagnostic pointing to explicit `session@node` sends.
- Destination-side policy evaluation (`evaluate_direct_send` in `src/core/policy.rs`) authorizes inbound remote messages against canonical `from_session@from_node` → `local_to_session`, supporting role selectors (`role:<name>` on local targets), exact qualified senders (`hank@laptop-1`), and node globs (`*@laptop-1`) with order-independent default-deny semantics and non-disclosing errors.

### Check

- Unit and broker tests verify local routing, self-node `session@<local-node>` normalization, unknown-node rejection (`UnknownRemoteNode`), `federation.mode: disabled` rejection of remote sends, sender-side and destination-side `policy.grants` matching `hank@laptop-1` and `*@laptop-1` against `role:<name>`, and non-disclosure of local session IDs on denial.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Extend `SendTarget` routing in `src/core/filter.rs` and `src/broker/send.rs` to distinguish `PeerAddress::Local` (including normalized self-node addresses) from `PeerAddress::Remote` routed via `ResolvedFederationConfig`.
2. Enforce the `@`-free invariant on newly registered local sessions in `src/broker/register.rs` when federation is active, rejecting ambiguous local names early with `DomainError::InvalidSessionId`.
3. Add destination-side `from_session@from_node` policy evaluation helper and tests in `src/core/policy.rs` and `src/broker/tests/policy.rs`, verifying order-independence and default-deny invariants.
