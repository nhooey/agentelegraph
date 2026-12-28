---
state: proposed
needs:
  - prefactoring-goal
  - config-and-addressing-goal
  - outbox-storage-and-ingest-goal
  - partition-semantics-and-ux-goal
  - multi-node-nspawn-testing-goal
---

# Multi-machine store-and-forward federation

Enable partition-tolerant peer-to-peer messaging across independent `agentelegraph` daemons on separate machines without Raft, consensus, or multi-master SQLite replication.
Each host remains the sole authoritative writer for its own local inbox while a durable SQLite outbox, idempotent authenticated ingest, and optional always-on relay forward `session@node` messages, delivery receipts, remote revokes, and acknowledgment transitions across arbitrary offline and laptop-sleep windows.

| Before | After |
| --- | --- |
| Cross-machine setups point every host at one shared broker over Tailscale or SSH, so sleeping laptops or WAN partitions stall sends and block local sessions | Each machine runs its own authoritative local daemon (`node.id`), zero-config single-host sessions stay byte-identical, and `session@node` sends commit locally to a SQLite outbox (`queued_for_peer`) and forward automatically on reconnect or through an optional relay |
| `messages.to_session` enforces a local `sessions` foreign key, `DeliveryState` covers only `pending`, `delivered`, and `revoked`, and no node-to-node ingest or anti-spoofing endpoint exists | Migration `0017` adds `federation_outbox`, `queued_for_peer`, and `(origin_node, envelope_id)` deduplication with full `InMemoryStore` and `store_differential` parity behind per-peer authenticated `POST /federation/ingest` and destination-side `policy.grants` |
| Multi-machine failure modes (network drops, disjoint laptop sleep, packet loss, `SIGKILL` crashes, and rogue-node spoofing) have no automated multi-host integration test harness | A declarative `aarch64-linux` NixOS `systemd-nspawn` test runner drives ephemeral `laptop-1`, `laptop-2`, and `relay` containers on an isolated bridge with real `ip`, `nft`, `tc netem`, and `SIGKILL` fault injection |

**Scope:** Protocol/schema evolution, preparatory refactoring, security hardening, and multi-node integration testing · Targets `nhooey/agentelegraph` core, storage (reserving migration `0017`), broker, HTTP server, NixOS/Darwin/Home Manager modules, `docs/networking.md`, and a Linux `systemd-nspawn` E2E runner · Zero behavior change when `node.id` and `federation` remain unconfigured.

## Decisions needed

| Decision | Recommended default | Blocks | Details in `_1-decisions.md` |
| --- | --- | --- | --- |
| Global envelope deduplication key surviving database wipes | `(origin_node, envelope_id)` using time-ordered UUIDv7 (`uuid` `v7` feature) plus `origin_message_id` metadata | `migration-0017-outbox-and-envelope-parity` | [Global envelope deduplication key](_1-decisions.md#global-envelope-deduplication-key) |
| Relay wakeup drain strategy for sleeping laptops | Supervised relay push plus authenticated startup and periodic `POST /federation/pull` drain from configured relay | `supervised-outbox-forwarder-and-relay-mode` | [Relay wake-drain transport](_1-decisions.md#relay-wake-drain-transport) |
| OrbStack `aarch64-linux` NixOS VM host capability verification | Verify VM reachability, `systemd-nspawn`, `ip`/`tc`/`nft`, and `aarch64-linux` Nix evaluation before running container E2E | `orbstack-aarch64-linux-vm-preflight-gate` | [OrbStack aarch64-linux NixOS VM preflight](_1-decisions.md#orbstack-aarch64-linux-nixos-vm-preflight) |

## Desired state

- Shared secret-source resolution, typed `NodeId` / `PeerAddress` / `EnvelopeId` parsing, unified local arrival fan-out, and FK-independent `prune_expired` seams land in behavior-preserving prefactoring commits ahead of federation features.
- Single-host deployments with `node.id: null` and `federation.mode: disabled` behave identically to single-broker mode with zero overhead or wire breakage, while configured nodes route bare `session` locally and `session@node` through the transactional SQLite outbox.
- Outbound federated `send` commits atomically in SQLite (`queued_for_peer` plus `federation_outbox` row), forwards via a supervised per-peer worker with bounded concurrency and exponential backoff, and supports optional `federation.mode: relay` custody bridging disjoint laptop sleep windows (`laptop-1 → relay → laptop-2`).
- Inbound `POST /federation/ingest` authenticates each peer per-node in constant time (env/file secrets only, zero inline YAML secrets), rejects forged `origin_node`, `_broker`, and `agentelegraph.*` metadata, enforces authoritative destination-side `policy.grants` on `from_session@from_node`, deduplicates idempotently, and fires `WakeupHub`, `PushChannelRegistry`, and `wake_command` through the unified local arrival path.
- `query`, `caller_awareness`, display IR, unread alerts, and `ack_timeout` leases report `queued_for_peer` honestly during partitions, support guaranteed local `revoke` before handoff versus best-effort remote `revoke` tombstones after handoff, and synchronize `delivery_receipt` and `ack` transitions (`accepted`/`started`/`finished`/`failed`) back to the origin node.
- An `aarch64-linux` (and `x86_64-linux`) declarative `systemd-nspawn` test runner (`nix run .#federation-nspawn-test`) exercises three ephemeral NixOS containers (`laptop-1`, `laptop-2`, `relay`) on an isolated `10.99.0.0/24` bridge under kernel-level partition, asymmetric drop, packet loss, `SIGKILL`, and spoofing fault injection.

### Check

- Behavior-preserving prefactoring commits pass the unchanged `cargo test`, `cargo clippy --all-targets`, and `nix flake check` suites before federation feature leaves execute.
- `src/storage/contract_tests.rs` and `tests/integration/store_differential/` `proptest` suites prove exact parity between `SqliteStore` (migration `0017`) and `InMemoryStore` across outbox enqueue, claim, retry, relay custody, idempotent ingest, revoke cancellation, reverse ack application, and restarts.
- In-process multi-broker HTTP integration tests verify partition queuing, relay store-and-forward, duplicate ingest idempotency, anti-spoofing (`401`/`403`), destination `policy.grants`, local versus remote `revoke`, reverse `ack` sync, and cross-node `wait_reply_seconds`.
- Post-gate, `nix run .#federation-nspawn-test` inside the `aarch64-linux` OrbStack NixOS VM passes all six kernel fault-injection scenarios (`ip link down`, disjoint sleep via `relay`, `nft` asymmetric drop + `tc netem` delay/loss, `SIGKILL` crash idempotency, and rogue-node spoofing) with clean teardown.

## Scope boundaries

### Non-Goals

- **Cross-node `to_filter` presence gossip and federated broadcasts:** Phase 2 extension; MVP supports explicit `session@node` addressing while `to_filter` remains strictly local to the calling node's inbox.
- **Permanent-identity live failover or multi-home session migration:** Phase 2 extension; each session has one authoritative home node, and cross-machine session identity migration is out of scope.
- **Built-in TLS, mTLS, or per-origin Ed25519 cryptographic envelope signatures:** Tailscale Grants and WireGuard `AllowedIPs` remain the encrypted transport perimeter paired with per-peer shared secrets; application-layer TLS/mTLS and cryptographic relay end-to-end signatures belong to a future hardening plan.
- **Real `headscale` or Tailscale control-plane E2E:** MVP verifies federation networking on an isolated Linux bridge (`10.99.0.0/24`) via `systemd-nspawn`; `headscale` tailnet E2E belongs to Phase 2.
- **External storage or multiplexer plugin wire protocols:** owned by [06 Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [07 Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- **Single-broker unread resolution (`0016`) and xAI Grok support:** owned by [16 Unread awareness resolution and plugin hygiene](../16%20Unread%20awareness%20resolution%20and%20plugin%20hygiene/_0-overview.md) and [15 xAI Grok support and README restructure](../15%20xAI%20Grok%20support%20and%20README%20restructure/_0-overview.md).

### Rabbit Holes

> [!WARNING]
> Do not rebuild the `messages` table in migration `0017` without accounting for Plan 16's migration `0016` columns (`unread_surfaced_at`, `unread_resolved_notified_at`); coordinate `0017` so `0016` lands first or preserve all prior `messages` columns and `sqlite_sequence` explicitly so no column is dropped on upgrade.
> Do not start `ack_deadline_at_ms` while a message is `queued_for_peer` or fake remote sessions as synthetic rows inside the local `sessions` table; fake rows corrupt `list_sessions`, `QueryView::Sessions`, and `prune_expired`, while premature ack leases cause false expiries across normal laptop sleep windows.
> Do not block `POST /messages/send` on WAN HTTP round-trips to a remote peer; commit to local SQLite and wake the supervised per-peer forwarder asynchronously so partitions never stall interactive sessions.
> Do not introduce a second daemon (`nats-server`, Raft cluster, or SQLite replicator) or inline plaintext secrets in YAML; keep federation 100% inside the single `agentelegraph` binary over WAL SQLite and env/file secrets.

## Architecture and domains

```mermaid
flowchart LR
  P1["01/01 SecretSource & HTTP seams"] --> C1["02/01 Node & federation config"]
  P2["01/02 NodeId & PeerAddress"] --> C1
  P2 --> S1["03/01 Migration 0017 & parity"]
  P3["01/03 Local arrival & prune seams"] --> S1
  C1 --> C2["02/02 Routing & destination policy"]
  S1 --> C2
  C1 --> S2["03/02 Authenticated ingest"]
  S1 --> S2
  P3 --> S2
  C2 --> S3["03/03 Forwarder & relay mode"]
  S2 --> S3
  S1 --> U1["04/01 Partition UX & alerts"]
  C2 --> U1
  S3 --> U2["04/02 Revoke & reverse ack sync"]
  U1 --> U2
  C1 --> T2["05/02 NixOS module & nspawn defs"]
  U2 --> T3["05/03 Nspawn fault-injection E2E"]
  T1["05/01 OrbStack VM preflight gate"] --> T3
  T2 --> T3
```

| Domain | Owns | Overview |
| --- | --- | --- |
| 01 Prefactoring | Behavior-preserving `SecretSource` extraction, background task supervisor, `NodeId`/`PeerAddress`/`EnvelopeId` newtypes, `notify_local_arrival`, and FK-independent `prune_expired` seams | [01 Prefactoring](01%20Prefactoring/_0-overview.md) |
| 02 Config and addressing | `node.id` and `federation.*` YAML/schema validation, bare vs. `session@node` routing, and authoritative destination-side `policy.grants` evaluation | [02 Config and addressing](02%20Config%20and%20addressing/_0-overview.md) |
| 03 Outbox storage and ingest | Migration `0017` (`messages` rebuild + `federation_outbox`), `InMemoryStore`/`store_differential` parity, authenticated `POST /federation/ingest` & `/pull`, supervised per-peer forwarder, and `relay` mode | [03 Outbox storage and ingest](03%20Outbox%20storage%20and%20ingest/_0-overview.md) |
| 04 Partition semantics and UX | Honest `queued_for_peer` reporting across `query`, `caller_awareness`, display IR, and alerts; guaranteed local vs. best-effort remote `revoke`; reverse `delivery_receipt` and `ack` sync | [04 Partition semantics and UX](04%20Partition%20semantics%20and%20UX/_0-overview.md) |
| 05 Multi-node nspawn testing | OrbStack `aarch64-linux` VM preflight gate, `nix/modules/nixos.nix` + `federation` Nix module options, ephemeral 3-container NixOS topologies, and kernel fault-injection E2E runner | [05 Multi-node nspawn testing](05%20Multi-node%20nspawn%20testing/_0-overview.md) |

- **Settled ADRs, reuse-ladder verification, and open decisions:** [`_1-decisions.md`](_1-decisions.md)
