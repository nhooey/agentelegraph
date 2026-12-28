---
state: implemented
needs:
  - node-identity-and-federation-config-schema
touches:
  - flake.nix
  - nix/modules/common-options.nix
  - nix/modules/nixos.nix
  - nix/nspawn/federation-nodes.nix
  - dev/checks/modules.nix
observed-commit: 8056581
---

# NixOS service module and nspawn topologies

## Observed state

`nix/modules/` ships only `darwin.nix` and `home-manager.nix` (`common-options.nix` has no `node` or `federation` options), and `flake.nix` exports no `nixosModules.agentelegraph` or declarative NixOS container module topologies for multi-node federation testing.

## Desired state

- `nix/modules/common-options.nix` declares typed `node.id` and `federation` (`mode`, `defaultRelay`, `peers.<name>` with `url`, `secretEnv`, `secretFile`, `via`, `trustedRelay`, `relayForNodes`, and bounded retry/timeout options) with compile-time Nix assertions mirroring `src/config/validate.rs` (including mutual exclusivity of `secretEnv`/`secretFile` and zero inline secrets) across NixOS, Darwin, and Home Manager.
- `nix/modules/nixos.nix` (exported from `flake.nix` as `nixosModules.agentelegraph` and `nixosModules.default`) wires `services.agentelegraph` into a hardened `systemd.services.agentelegraph` unit with persistent state directory, generated YAML config passed via `--config`, `Restart = "on-failure"`, and secret-file readability without storing secrets in `/nix/store`.
- `nix/nspawn/federation-nodes.nix` exports reusable NixOS container modules for `relay` (`federation.mode = "relay"`), `laptop1` (peer `laptop2` + fallback `relay`), and `laptop2` (peer `laptop1` + fallback `relay`, enforced `policy.grants`, and a `wake_command` permanent identity) compatible with `pkgs.testers.runNixOSTest`'s `containers.<name>` backend, reading ephemeral per-peer test secrets provisioned outside `/nix/store` at test runtime.
- `dev/checks/modules.nix` evaluates valid and invalid `node`/`federation` option combinations across Darwin, Home Manager, and NixOS modules.

### Check

- `nix flake check` passes all module evaluation and assertion checks (including rejecting inline secrets, missing `node.id` when federation is enabled, and invalid `via` aliases) plus formatting (`nix fmt`).
- Evaluating the three container modules in `nix/nspawn/federation-nodes.nix` succeeds purely without network access or privileged host mutations.

## Transition

1. Extend `nix/modules/common-options.nix` with `node` and `federation` options, YAML serialization, and `mkAssertions` validation rules.
2. Add `nix/modules/nixos.nix` wiring `systemd.services.agentelegraph` and export `nixosModules.agentelegraph` / `default` from `flake.nix`.
3. Create `nix/nspawn/federation-nodes.nix` defining reusable `relay`, `laptop1`, and `laptop2` container modules for `pkgs.testers.runNixOSTest` and add module evaluation checks to `dev/checks/modules.nix`.
