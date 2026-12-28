---
state: implemented
needs:
  - shared-secret-source-and-http-auth-seams
  - typed-node-and-peer-addressing-seams
  - local-arrival-fan-out-and-store-boundary-seams
---

# Prefactoring

Restructure existing secret-source resolution, background task supervision, peer addressing, local arrival fan-out, and session-pruning seams in behavior-preserving commits so federation plugs into single canonical abstractions with zero copy-paste duplication.

## Desired state

- Env/file secret configuration, validation, and injectable loading share one `SecretSource` unit across `server.admin_token_*`, `sessions.identities.<id>.secret_*`, and `federation.peers.<node>.secret_*` while preserving current config keys and error semantics.
- Pure `NodeId`, `PeerAddress`, and `EnvelopeId` newtypes exist alongside `SessionId` in `src/core/model/ids.rs`, keeping all single-host operations byte-identical while preparing clean `@node` parsing.
- Local message arrival fan-out (`WakeupHub`, `PushChannelRegistry`, `wake_command`, and `RecipientStatus` classification) lives in one `BrokerService::notify_local_arrival` helper, and `prune_expired` deletes expired local session messages explicitly rather than relying on SQLite `ON DELETE CASCADE`.

### Check

- Every prefactoring leaf lands in its own commit with zero behavioral changes, keeping the entire existing `cargo test`, `cargo clippy --all-targets`, and `nix flake check` suites green without modifying existing behavioral assertions.

## Scope boundaries

### Non-Goals

- Adding `node.*` or `federation.*` config keys, migration `0017`, HTTP `/federation/*` routes, or outbox workers (owned by Domains `02` through `04`).

## Leaf split

- `01 Shared secret source and HTTP auth seams.md`: unify env/file secret validation and loading, reserve `/federation` in `RESERVED_MCP_PATH_PREFIXES`, and generalize the HTTP server background task supervisor.
- `02 Typed node and peer addressing seams.md`: introduce pure `NodeId`, `PeerAddress`, and `EnvelopeId` value types with property and unit tests while preserving all single-host behavior.
- `03 Local arrival fan-out and store boundary seams.md`: extract `BrokerService::notify_local_arrival` from `src/broker/send.rs` and decouple `prune_expired` message cleanup from SQLite foreign-key cascade.
