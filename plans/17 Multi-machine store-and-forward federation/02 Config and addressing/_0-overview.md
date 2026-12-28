---
state: implemented
needs:
  - node-identity-and-federation-config-schema
  - host-scoped-routing-and-destination-policy
---

# Config and addressing

Define the declarative `node` and `federation` YAML configuration contract, route bare versus `session@node` targets cleanly without breaking zero-config single-host sessions, and establish authoritative destination-side `policy.grants` evaluation for cross-node senders.

## Desired state

- `config/defaults.yaml`, `config/schema.yaml`, and `AppConfig` declare optional `node.id` and `federation` (`mode`, `peers`, `default_relay`, bounded backoff/concurrency/timeout settings) with zero behavior change when left at shipped defaults (`node.id: null`, `federation.mode: disabled`).
- Every configured peer under `federation.peers.<node>` validates its `NodeId`, `http://`/`https://` endpoint URL via `url::Url`, env/file secret source (zero inline secrets), and optional relay/routing relationships via `agentelegraph config check`.
- `send` routes bare `session` and `session@<local-node>` locally while routing `session@<remote-node>` through the federation outbox path, rejecting unconfigured remote nodes and cross-node `to_filter` cleanly with typed errors.
- Destination-side `policy.grants` evaluates canonical `from_session@from_node` → `to_session` using the additive, default-deny, order-independent policy engine with non-disclosing denial errors.

### Check

- `agentelegraph config check` and `src/config/tests/` validate valid and invalid `node`/`federation` YAML configs (including inline-secret rejection, self-peer rejection, unknown `via` relay aliases, and malformed URLs) and confirm shipped schema generation matches `config/schema.yaml`.
- Broker routing and policy unit tests verify bare local routing, self-node normalization, remote peer resolution, sender-side and destination-side `policy.grants` enforcement on `from_session@from_node`, and non-disclosure of unauthorized local session IDs.

## Scope boundaries

### Non-Goals

- Outbox SQLite schema, HTTP `/federation/*` endpoints, and background forwarding workers (owned by `03 Outbox storage and ingest`).
- Cross-node `to_filter` presence gossip (Phase 2 Non-Goal).

## Leaf split

- `01 Node identity and federation config schema.md`: add `node` and `federation` configuration models, shipped defaults, JSON Schema, `url 2.5.9` validation, and startup peer-secret resolution.
- `02 Host-scoped routing and destination policy.md`: wire `PeerAddress` routing in `send`, enforce local `SessionId` `@`-ban on newly registered sessions when federation is enabled, and evaluate destination-side `policy.grants` on `from_session@from_node`.
