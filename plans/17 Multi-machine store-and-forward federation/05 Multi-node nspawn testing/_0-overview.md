---
state: proposed
needs:
  - orbstack-aarch64-linux-vm-preflight-gate
  - nixos-service-module-and-nspawn-topologies
  - nspawn-federation-fault-injection-runner
---

# Multi-node nspawn testing

Verify multi-machine federation under real Linux network namespaces, `systemd` service supervision, and kernel-level fault injection using three ephemeral `systemd-nspawn` NixOS containers (`laptop-1`, `laptop-2`, `relay`) on an isolated bridge inside an `aarch64-linux` OrbStack NixOS VM.

## Desired state

- An `aarch64-linux` OrbStack NixOS VM host capability preflight gate confirms `systemd-nspawn`, `iproute2`, `nftables`, `tc netem`, and `aarch64-linux` Nix evaluation before running container E2E tests.
- `nix/modules/nixos.nix` (`nixosModules.agentelegraph`) plus `node` and `federation` options in `nix/modules/common-options.nix` wire `agentelegraph` cleanly on NixOS, Darwin, and Home Manager, and define three declarative `boot.isContainer = true` NixOS container toplevels (`laptop-1`, `laptop-2`, `relay`) on `10.99.0.0/24`.
- `apps.<linux-system>.federation-nspawn-test` (`src/bin/federation_nspawn_e2e/`) boots the three ephemeral containers on an isolated host bridge (`br-agtel99`), executes six kernel-level fault-injection scenarios (`ip link down`, disjoint laptop sleep via `relay`, `nft` asymmetric drop + `tc netem` loss/delay, `SIGKILL` crash idempotency, and rogue-node spoofing / policy denial), tears down cleanly on every exit path, and `docs/networking.md` documents multi-machine federation setup and security boundaries.

### Check

- `nix flake check` evaluates `nixosModules.agentelegraph`, Darwin/Home Manager `federation` options, and Linux container toplevel derivations cleanly without weakening the Nix sandbox.
- Post-gate, `nix run .#federation-nspawn-test` passes all six scenarios inside the `aarch64-linux` OrbStack NixOS VM with zero leftover containers or bridge interfaces.

## Scope boundaries

### Non-Goals

- Real `headscale` or Tailscale control-plane E2E containers (Phase 2 Non-Goal).
- Running privileged `systemd-nspawn` containers inside pure `nix flake check` sandbox builds (execution stays an explicit opt-in Linux flake app).

## Leaf split

- `01 OrbStack aarch64-linux VM preflight gate.md`: lightweight `state: proposed` capability gate confirming `systemd-nspawn`, `ip`/`tc`/`nft`, and `aarch64-linux` builds inside the OrbStack NixOS VM.
- `02 NixOS service module and nspawn topologies.md`: add `nix/modules/nixos.nix`, extend `common-options.nix` with `node` and `federation`, define the 3 ephemeral NixOS container topologies, and add module evaluation checks.
- `03 Nspawn federation fault-injection runner.md`: implement `src/bin/federation_nspawn_e2e/` (`apps.<linux-system>.federation-nspawn-test`) executing all 6 fault-injection scenarios and update `docs/networking.md`.
