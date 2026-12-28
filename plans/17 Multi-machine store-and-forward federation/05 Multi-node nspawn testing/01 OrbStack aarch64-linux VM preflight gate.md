---
state: implemented
---

# OrbStack aarch64-linux VM preflight gate

## Desired state

- An `aarch64-linux` OrbStack NixOS VM is live and reachable from the local development environment with verified support for all four `systemd-nspawn` federation test prerequisites:
  - **Container runtime:** `systemd-nspawn --version`, ephemeral container boot (`--boot --ephemeral --bind-ro=/nix/store`), and pure sandboxed `pkgs.testers.runNixOSTest` (`containers.<name>`) succeed without requiring nested KVM.
  - **Isolated bridge networking:** isolated Linux bridge and `veth` attachment succeed both on a host test bridge and inside `runNixOSTest`'s private netns.
  - **Kernel fault-injection primitives:** `ip link set <veth> down/up`, dual-stack `nft bridge` drop rules (`ether type { ip, ip6 }`), `tc qdisc add dev <veth> root netem delay 100ms loss 20%` (`sch_netem`), and `/dev/net/tun` inside `systemd-nspawn` execute cleanly on the VM kernel.
  - **Nix build pipeline:** `nix build .#packages.aarch64-linux.agentelegraph` and a remote-built multi-container `runNixOSTest` chaos smoke check succeed cleanly from macOS via `/etc/nix/machines`.

### Check

- All four probe results (plus the `5.00s` pure sandboxed `pkgs.testers.runNixOSTest` `containers.<name>` chaos smoke check and VM design constraints) are empirically confirmed and recorded in `_1-decisions.md`.
