---
state: implemented
needs: [nix-packaging, shipped-defaults-config]
touches: [nix/, flake.nix]
observed-commit: 8922160
---

# Launchd Nix modules

## Observed state

`flake.nix` exports no Nix modules, service wiring, or macOS `launchd` plist template.

## Desired state

- `flake.nix` exposes `homeManagerModules.default` (`homeManagerModules.agentelegraph`) and `darwinModules.default` (`darwinModules.agentelegraph`).
- Both modules configure a macOS `launchd` user agent (`KeepAlive`, `RunAtLoad`, loopback bind, managed config file or CLI overrides, and log paths) so the broker starts on login and restarts cleanly on failure.
- A standalone `launchd` plist template ships under `nix/` (and in the package's share directory) for users outside `home-manager` or `nix-darwin`.
- Flake checks evaluate both modules cleanly without requiring live macOS `launchd` registration.

## Transition

- Create the standalone `launchd` plist template in `nix/launchd-agent.plist.in` and install it in the package output.
- Implement the `home-manager` module in `nix/home-manager-module.nix` and the `nix-darwin` module in `nix/darwin-module.nix` sharing common option definitions.
- Export `homeManagerModules` and `darwinModules` from `flake.nix` and add module evaluation checks to `nix flake check`.
