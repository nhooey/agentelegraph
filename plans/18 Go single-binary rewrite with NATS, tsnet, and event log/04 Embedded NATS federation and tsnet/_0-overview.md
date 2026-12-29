---
state: implemented
needs:
  - embedded-nats-jetstream-leaf-node-federation-engine
  - opt-in-embedded-tsnet-transport-and-tailscale-grants
---

# Embedded NATS federation and tsnet

Replace custom SQLite outbox polling, backoff workers, and HTTP `/federation/{ingest,pull}` plumbing with an in-process embedded `nats-server` (`v2.15.4`, JetStream + Leaf Nodes + `InProcessServer`) inside `agentelegraph serve`, and layer opt-in embedded `tailscale.com/tsnet` (`v1.106.7`) for zero-daemon tailnet HTTP/MCP and `WhoIs`/Grants-authenticated NATS Leaf Nodes while preserving 100% offline operation when disabled.

## Desired state

- Embedded `nats-server` runs strictly in-process inside `agentelegraph serve` (zero external daemon, zero listening port when `federation.mode: disabled`), delivering `session@node` store-and-forward queuing, relay custody across disjoint laptop sleep windows, pre-handoff local `revoke` via JetStream `DeleteMsg`, post-handoff remote `revoke` tombstones, reverse `delivery_receipt` and `ack` sync, per-peer NATS credentials and subject-prefix ACLs, and immediate `Msg.Term()` dead-lettering on permanent `403` policy denials.
- Opt-in `tailscale.com/tsnet` (default `tailscale.enabled: false`, built with upstream `ts_omit_*` pruning behind a `TailnetProvider` build-tag seam) exposes tailnet HTTP/MCP (`Listen`/`ListenTLS`) and authenticated NATS LeafNode loopback bridges guarded by `LocalClient.WhoIs` and Tailscale Grants (`tailcfg.PeerCapMap`) without impairing offline loopback or sandboxed `systemd-nspawn` execution.

### Check

- In-process multi-node Go federation tests verify direct send/reply/wake/ack, hard partitions with pre-handoff local `revoke`, strictly disjoint sleep via `relay`, duplicate delivery idempotency, process restart recovery, rogue-node subject/origin spoofing rejection, and permanent `403` policy dead-lettering with zero retry loops.
- `TailnetProvider` unit and mock-listener tests verify fail-closed `WhoIs`/`PeerCapMap` enforcement, env/file-only `auth_key` loading, zero network activity when `tailscale.enabled: false`, and clean compilation under both default (`ts_omit_*`) and `-tags notsnet` builds.

## Scope boundaries

### Non-Goals

- Multi-node `systemd-nspawn` kernel chaos wiring and NixOS module options (owned by `conformance-chaos-testing-and-cutover-goal`).
- Cross-node `to_filter` presence gossip or per-origin Ed25519 envelope signatures.

## Leaf split

- `01 Embedded NATS JetStream leaf-node federation engine.md`: in-process `nats-server` (`v2.15.4`), `nats.go/jetstream` (`v1.56.0`) streams and Leaf Nodes, anti-spoofing subject ACLs, local/remote revoke, reverse ack sync, and `GET /federation/status`.
- `02 Opt-in embedded tsnet transport and Tailscale Grants.md`: `TailnetProvider` seam (`ts_omit_*` + `-tags notsnet`), `tsnet.Server` HTTP/TLS listeners, `WhoIs`/`PeerCapMap` authorization, and loopback splice bridge for NATS Leaf Nodes.
