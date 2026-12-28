---
state: implemented
needs:
  - orbstack-aarch64-linux-vm-preflight-gate
  - nixos-service-module-and-nspawn-topologies
  - nspawn-federation-fault-injection-runner
---

# Multi-node nspawn testing

Verify multi-machine federation under real Linux network namespaces, `systemd` service supervision, and kernel-level fault injection using three `systemd-nspawn` NixOS containers (`laptop-1`, `laptop-2`, `relay`) driven inside an opt-in pure sandboxed `pkgs.testers.runNixOSTest` (`containers.<name>`) Linux flake output (`legacyPackages.<linux-system>.tests.federation-nspawn`).

## Desired state

- The `aarch64-linux` NixOS container host capability gate is empirically cleared (`systemd-nspawn`, `iproute2`, `nftables`, `tc netem`, `/dev/net/tun`, `aarch64-linux` Nix remote builds, and `5.00s` sandboxed `pkgs.testers.runNixOSTest` `containers.<name>` chaos tests).
- `nix/modules/nixos.nix` (`nixosModules.agentelegraph`) plus `node` and `federation` options in `nix/modules/common-options.nix` wire `agentelegraph` cleanly on NixOS, Darwin, and Home Manager, and `nix/nspawn/federation-nodes.nix` exports reusable NixOS container modules for `relay`, `laptop-1`, and `laptop-2`.
- `legacyPackages.<linux-system>.tests.federation-nspawn` (defined in `dev/tests/federation-nspawn.nix`, exposed from `dev/flake-module.nix` via `partitionedAttrs.legacyPackages = "dev"` in `flake.nix`, and kept out of default `checks.<linux-system>` so stock Linux hosts without `uid-range`/`devnet` daemon features still pass `nix flake check` cleanly) uses `pkgs.testers.runNixOSTest` with `containers.{relay,laptop1,laptop2}` and standalone `tests/nspawn/federation_chaos.py` to execute all six kernel-level fault-injection scenarios (`ip link down`, disjoint laptop sleep via `relay`, dual-stack `nft bridge` asymmetric drop + `tc netem` loss/delay, `SIGKILL` crash idempotency, and rogue-node spoofing / policy denial) with zero `sudo` or host bridge mutation, and `docs/networking.md` documents multi-machine federation setup and security boundaries.

### Check

- `nix flake check` evaluates `nixosModules.agentelegraph`, Darwin/Home Manager `federation` options, and container module definitions cleanly on Darwin and on stock Linux hosts without `uid-range`/`devnet` daemon features.
- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn` (or `x86_64-linux`, from macOS via a Linux remote builder supporting `nixos-test`, `uid-range`, and `devnet`, or natively on Linux) passes all six fault-injection scenarios inside the Nix sandbox.

## Scope boundaries

### Non-Goals

- Real `headscale` or Tailscale control-plane E2E containers (Phase 2 Non-Goal; `/dev/net/tun` inside host `systemd-nspawn` is verified ready when needed).
- QEMU-backed `runNixOSTest` `nodes` requiring `/dev/kvm`.

## Leaf split

- `01 OrbStack aarch64-linux VM preflight gate.md`: verified capability gate confirming `systemd-nspawn`, `ip`/`tc`/`nft`, `/dev/net/tun`, `aarch64-linux` remote builds, and pure sandboxed `runNixOSTest` `containers.<name>` chaos execution.
- `02 NixOS service module and nspawn topologies.md`: add `nix/modules/nixos.nix`, extend `common-options.nix` with `node` and `federation`, define reusable `relay`/`laptop-1`/`laptop-2` container modules in `nix/nspawn/federation-nodes.nix`, and add module evaluation checks.
- `03 Nspawn federation fault-injection runner.md`: wire opt-in pure sandboxed `pkgs.testers.runNixOSTest` (`containers.<name>`) as `legacyPackages.<linux-system>.tests.federation-nspawn` via `flake.nix`, `dev/flake-module.nix`, and `dev/tests/federation-nspawn.nix` with standalone `tests/nspawn/federation_chaos.py` covering all 6 chaos scenarios and update `docs/networking.md`.
