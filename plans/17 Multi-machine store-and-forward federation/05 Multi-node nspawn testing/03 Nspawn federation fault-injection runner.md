---
state: implemented
needs:
  - remote-revoke-tombstones-and-reverse-ack-sync
  - orbstack-aarch64-linux-vm-preflight-gate
  - nixos-service-module-and-nspawn-topologies
touches:
  - flake.nix
  - dev/flake-module.nix
  - dev/tests/federation-nspawn.nix
  - tests/nspawn/federation_chaos.py
  - docs/networking.md
observed-commit: 73108ac
---

# Nspawn federation fault-injection runner

## Observed state

`agentelegraph` has local tmux E2E (`src/bin/mux_e2e/`) and live agent tests (`src/bin/live_agents_test/`), but no multi-node Linux `systemd-nspawn` chaos test exercising isolated daemons under real kernel partitions, packet loss, crashes, and rogue-node spoofing, and `docs/networking.md` covers only single-broker Tailscale/WireGuard/SSH topologies.
In addition, `flake.nix` partitions only `checks`, `devShells`, and `formatter` into `dev/`, exposing no opt-in Linux `legacyPackages.<linux-system>.tests` attribute for daemon-feature-gated container suites.

## Desired state

- `dev/tests/federation-nspawn.nix` wires an opt-in pure sandboxed `pkgs.testers.runNixOSTest` derivation exposed as `legacyPackages.<linux-system>.tests.federation-nspawn` (via `partitionedAttrs.legacyPackages = "dev"` in `flake.nix` and Linux-only `legacyPackages` wiring in `dev/flake-module.nix`, deliberately omitted from default `checks.<linux-system>` so stock Linux hosts without `uid-range`/`devnet` daemon features still pass `nix flake check` cleanly) using `containers = { relay = ...; laptop1 = ...; laptop2 = ...; }` from `nix/nspawn/federation-nodes.nix` and loading standalone `tests/nspawn/federation_chaos.py` via `builtins.readFile` (zero inline scripts, zero `sudo`, zero host bridge mutation, automatic netns teardown).
- `tests/nspawn/federation_chaos.py` provisions runtime `0o600` per-peer test secrets inside each container's `/run/agentelegraph-secrets/`, starts `agentelegraph.service` on all three containers, and verifies six end-to-end fault-injection scenarios using `agentelegraph` CLI / HTTP assertions and real kernel chaos primitives (matching `ether type { ip, ip6 }` on `nft bridge` rules to prevent IPv6 dual-stack bypass):
  - **Direct send, reply, wake, and ack:** `hank@laptop1` → `agnes@laptop2` wakes a parked listener and `wake_command` identity, receives a reply, and syncs `accepted`/`started`/`finished` acks back to `laptop1`.
  - **Hard partition (`ip link down`) and guaranteed local revoke:** drops `laptop2`'s `veth` (`ip link set laptop2-eth1 down`), verifies `queued_for_peer` and honest `caller_awareness`, revokes one queued message locally, restores the link, and asserts the non-revoked message delivers once while the revoked message never arrives.
  - **Disjoint laptop sleep windows via `relay`:** drops `laptop2-eth1`, sends from `laptop1` through `relay`, drops `laptop1-eth1`, restores `laptop2-eth1`, and asserts `laptop2` drains the buffered message with zero simultaneous uptime while its reverse `ack` buffers at `relay` until `laptop1` wakes.
  - **Asymmetric `nft bridge` drop and `tc netem` loss/delay:** injects `tc qdisc add dev laptop1-eth1 root netem delay 100ms loss 20%` and a dual-stack `nft bridge` drop rule (`ether type { ip, ip6 }`) forcing retries after destination commit, asserting exact once-only ingest deduplication.
  - **`SIGKILL` crash idempotency:** kills `agentelegraph.service` on `laptop1`, `relay`, and `laptop2` with `systemctl kill -s SIGKILL` mid-transfer, restarts cleanly, and asserts WAL-mode SQLite outbox recovery with zero message loss or duplicates.
  - **Rogue-node spoofing and destination policy denial:** sends forged `origin_node`, forged `_broker` / `agentelegraph.*` payloads, invalid peer tokens, and policy-denied `from_session@from_node` directly to `laptop2`, asserting `401`/`403` rejection, zero rows written, and no retry loops.
- `docs/networking.md` documents multi-machine store-and-forward federation topologies (direct Tailscale/WireGuard peers plus optional relay), security perimeter invariants, partition semantics (`queued_for_peer`, local vs. remote `revoke`, `ack` sync), and running the opt-in suite via `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn` (or `x86_64-linux`).

### Check

- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn` (or `x86_64-linux`, run from macOS via `/etc/nix/machines` remote builder or natively on Linux with `nixos-test`, `uid-range`, and `devnet` system features) passes all six chaos scenarios inside the pure Nix sandbox with zero `sudo` or host state mutation.
- `nix fmt` and `nix flake check` pass cleanly on Darwin and on stock Linux hosts without `uid-range`/`devnet` daemon features, and `tests/nspawn/federation_chaos.py` satisfies Python lint/functional hygiene with zero inline scripts in `.nix`.
- `docs/networking.md` adheres to one-sentence-per-line Markdown hygiene with zero private repo names or local home paths.

## Transition

1. Create standalone `tests/nspawn/federation_chaos.py` implementing runtime secret provisioning, dual-stack `nft bridge` / `ip link` / `tc netem` / `SIGKILL` chaos helpers, and the six federation scenario assertions.
2. Add `dev/tests/federation-nspawn.nix` calling `pkgs.testers.runNixOSTest` with `containers.{relay,laptop1,laptop2}` from `nix/nspawn/federation-nodes.nix` and `testScript = builtins.readFile ../../tests/nspawn/federation_chaos.py`, add `legacyPackages = "dev";` to `partitionedAttrs` in `flake.nix`, and expose `legacyPackages.<linux-system>.tests.federation-nspawn` conditionally on Linux in `dev/flake-module.nix` without adding it to `checks.<linux-system>`.
3. Update `docs/networking.md` with concise multi-machine federation guidance and verify both `nix flake check` and `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn` end to end.
