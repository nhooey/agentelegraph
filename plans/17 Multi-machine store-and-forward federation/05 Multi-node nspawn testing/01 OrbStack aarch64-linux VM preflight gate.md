---
state: proposed
---

# OrbStack aarch64-linux VM preflight gate

## Desired state

- An `aarch64-linux` OrbStack NixOS VM is live and reachable from the local development environment with verified support for all four `systemd-nspawn` federation test prerequisites:
  - **Container runtime:** `systemd-nspawn --version` and ephemeral container boot (`--boot --ephemeral --bind-ro=/nix/store`) succeed inside the VM without requiring nested KVM.
  - **Isolated bridge networking:** creating and tearing down a dedicated Linux bridge (`ip link add br-agtel99 type bridge`) and attaching container `veth` peers (`--network-bridge=br-agtel99`) succeeds under the VM's `CAP_NET_ADMIN` capabilities.
  - **Kernel fault-injection primitives:** `ip link set <veth> down/up`, `nft` table/chain drop rules (`nftables`), and `tc qdisc add dev <veth> root netem delay 100ms loss 20%` (`sch_netem`) execute cleanly on the VM kernel.
  - **Nix build pipeline:** `nix build .#packages.aarch64-linux.agentelegraph` evaluates and builds cleanly inside the VM.

### Check

- All four probe results (kernel version, `systemd-nspawn` boot test, `nft`/`tc netem` support, and `aarch64-linux` package build) are empirically confirmed and noted before moving this gate to `implemented` and running `03 Nspawn federation fault-injection runner.md`.
