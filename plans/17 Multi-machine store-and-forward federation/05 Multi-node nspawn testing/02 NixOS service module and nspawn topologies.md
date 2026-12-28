---
state: proposed
needs:
  - node-identity-and-federation-config-schema
touches:
  - flake.nix
  - nix/modules/common-options.nix
  - nix/modules/nixos.nix
  - nix/nspawn/federation-nodes.nix
  - dev/checks/modules.nix
observed-commit: 25a09db
---

# NixOS service module and nspawn topologies

## Observed state

`nix/modules/` ships only `darwin.nix` and `home-manager.nix` (`common-options.nix` has no `node` or `federation` options), and `flake.nix` exports no `nixosModules.agentelegraph` or declarative `boot.isContainer = true` NixOS container definitions for multi-node federation testing.

## Desired state

- `nix/modules/common-options.nix` declares typed `node.id` and `federation` (`mode`, `defaultRelay`, `peers.<name>` with `url`, `secretEnv`, `secretFile`, `via`, `trustedRelay`, `relayForNodes`, and bounded retry/timeout options) with compile-time Nix assertions mirroring `src/config/validate.rs` (including mutual exclusivity of `secretEnv`/`secretFile` and zero inline secrets) across NixOS, Darwin, and Home Manager.
- `nix/modules/nixos.nix` (exported from `flake.nix` as `nixosModules.agentelegraph` and `nixosModules.default`) wires `services.agentelegraph` into a hardened `systemd.services.agentelegraph` unit with persistent state directory, generated YAML config passed via `--config`, `Restart = "on-failure"`, and secret-file readability without storing secrets in `/nix/store`.
- `nix/nspawn/federation-nodes.nix` declares three pure `lib.nixosSystem` container configurations (`boot.isContainer = true`, `systemd.network.enable = true`, `networking.useDHCP = false`) for Linux systems (`aarch64-linux`, `x86_64-linux`): `relay` (`10.99.0.10/24`, `federation.mode = "relay"`), `laptop-1` (`10.99.0.11/24`, peer `laptop-2` + fallback `relay`), and `laptop-2` (`10.99.0.12/24`, peer `laptop-1` + fallback `relay`, enforced `policy.grants`, and a `wake_command` permanent identity), reading peer secrets from runtime-mounted `/run/agentelegraph-secrets/` files.
- `dev/checks/modules.nix` evaluates valid and invalid `node`/`federation` option combinations across Darwin, Home Manager, and NixOS modules.

### Check

- `nix flake check` passes all module evaluation and assertion checks (including rejecting inline secrets, missing `node.id` when federation is enabled, and invalid `via` aliases) plus formatting (`nix fmt`).
- On `aarch64-linux` / `x86_64-linux`, evaluating the three container toplevels in `nix/nspawn/federation-nodes.nix` succeeds purely without network access or privileged sandbox escapes.

## Transition

1. Extend `nix/modules/common-options.nix` with `node` and `federation` options, YAML serialization, and `mkAssertions` validation rules.
2. Add `nix/modules/nixos.nix` wiring `systemd.services.agentelegraph` and export `nixosModules.agentelegraph` / `default` from `flake.nix`.
3. Create `nix/nspawn/federation-nodes.nix` defining the `relay`, `laptop-1`, and `laptop-2` `boot.isContainer = true` topologies and add module evaluation checks to `dev/checks/modules.nix`.
