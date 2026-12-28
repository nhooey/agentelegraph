---
state: proposed
needs:
  - remote-revoke-tombstones-and-reverse-ack-sync
  - orbstack-aarch64-linux-vm-preflight-gate
  - nixos-service-module-and-nspawn-topologies
touches:
  - Cargo.toml
  - flake.nix
  - nix/crane.nix
  - src/bin/federation_nspawn_e2e/main.rs
  - src/bin/federation_nspawn_e2e/topology.rs
  - src/bin/federation_nspawn_e2e/faults.rs
  - src/bin/federation_nspawn_e2e/scenarios.rs
  - docs/networking.md
observed-commit: 25a09db
---

# Nspawn federation fault-injection runner

## Observed state

`agentelegraph` has local tmux E2E (`src/bin/mux_e2e/`) and live agent tests (`src/bin/live_agents_test/`), but no multi-node Linux container test binary capable of booting isolated daemons and injecting real kernel-level network partitions, packet loss, crashes, and rogue-node spoofing, and `docs/networking.md` covers only single-broker Tailscale/WireGuard/SSH topologies.

## Desired state

- A declarative Rust binary (`agentelegraph-federation-nspawn-e2e` under `src/bin/federation_nspawn_e2e/`, exposed on Linux systems as `apps.<system>.federation-nspawn-test`) provisions an isolated bridge (`br-agtel99`, `10.99.0.1/24`), generates ephemeral `0o600` per-peer test secrets in a temporary directory, boots the three NixOS container toplevels (`relay`, `laptop-1`, `laptop-2`) with `systemd-nspawn --boot --ephemeral --bind-ro=/nix/store --network-bridge=br-agtel99`, and tears down every container, `nft` table, `tc` qdisc, and bridge via RAII drop guards even on failure or `SIGINT`.
- The runner executes and reports six end-to-end fault-injection scenarios deterministically:
  - **Direct send, reply, wake, and ack:** `hank@laptop-1` → `agnes@laptop-2` wakes a parked listener and `wake_command` identity, receives a reply, and syncs `accepted`/`started`/`finished` acks back to `laptop-1`.
  - **Hard partition (`ip link down`) and guaranteed local revoke:** drops `laptop-2`'s `veth`, verifies `queued_for_peer` and honest `caller_awareness`, revokes one queued message locally, restores the link, and asserts the non-revoked message delivers once while the revoked message never arrives.
  - **Disjoint laptop sleep windows via `relay`:** drops `laptop-2`, sends from `laptop-1` through `relay`, drops `laptop-1`, restores `laptop-2`, and asserts `laptop-2` drains the buffered message with zero simultaneous uptime while its reverse `ack` buffers at `relay` until `laptop-1` wakes.
  - **Asymmetric `nft` drop and `tc netem` loss/delay:** injects `tc qdisc netem delay 150ms 50ms loss 30%` and an asymmetric `nft` response drop forcing retries after destination commit, asserting exact once-only ingest deduplication.
  - **`SIGKILL` crash idempotency:** kills `agentelegraph` daemons on `laptop-1`, `relay`, and `laptop-2` with `SIGKILL` mid-transfer, restarts via `systemctl`, and asserts WAL-mode SQLite outbox recovery with zero message loss or duplicates.
  - **Rogue-node spoofing and destination policy denial:** sends forged `origin_node`, forged `_broker` / `agentelegraph.*` payloads, invalid peer tokens, and policy-denied `from_session@from_node` directly to `laptop-2`, asserting `401`/`403` rejection, zero rows written, and no retry loops.
- `docs/networking.md` documents multi-machine store-and-forward federation topologies (direct Tailscale/WireGuard peers plus optional relay), security perimeter invariants, partition semantics (`queued_for_peer`, local vs. remote `revoke`, `ack` sync), and running `nix run .#federation-nspawn-test`.

### Check

- `nix flake check` compiles `agentelegraph-federation-nspawn-e2e` cleanly under `cargo clippy --all-targets` and passes unit tests for scenario orchestration and fault-command builders on both Darwin and Linux.
- Inside the preflight-verified `aarch64-linux` OrbStack NixOS VM, `nix run .#federation-nspawn-test` passes all six scenarios with zero leftover `machinectl` containers, `nft` tables, or `br-agtel99` interfaces.
- `docs/networking.md` adheres to one-sentence-per-line Markdown hygiene with zero private repo names or local home paths.

## Transition

1. Add `[[bin]] name = "agentelegraph-federation-nspawn-e2e"` in `Cargo.toml` and build modules for bridge/container lifecycle (`topology.rs`), `ip`/`nft`/`tc`/`SIGKILL` fault guards (`faults.rs`), and the six scenario assertions (`scenarios.rs`) using typed `BrokerClient` and `FederationClient` calls.
2. Wire `apps.<linux-system>.federation-nspawn-test` in `flake.nix` and `nix/crane.nix` passing the pre-built container toplevel paths from `nix/nspawn/federation-nodes.nix` and runtime tools (`systemd`, `iproute2`, `nftables`, `agentelegraph`).
3. Update `docs/networking.md` with concise multi-machine federation guidance and run the full six-scenario suite in the OrbStack `aarch64-linux` NixOS VM.
