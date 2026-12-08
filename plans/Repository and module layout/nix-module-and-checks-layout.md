---
state: implemented
needs: []
touches:
  - nix/
  - flake.nix
  - AGENTS.md
  - README.md
observed-commit: a92ea30
---

# Modular Nix modules and checks layout

## Observed state

`nix/` places five flat files (`common-options.nix`, `darwin-module.nix`, `home-manager-module.nix`, `harness-permissions.nix`, `launchd-agent.plist.in`) at one level while `flake.nix` (471 lines) inlines every check derivation (`mux-e2e-shellcheck`, `agy-workaround-canary`, `mux-e2e-cli`, `home-manager-module-eval`, `darwin-module-eval`, `harness-permissions`).

## Desired state

- `nix/` separates service modules, checks, and shared exports cleanly so `flake.nix` stays concise and scannable:
  - `nix/modules/common-options.nix`
  - `nix/modules/darwin.nix`
  - `nix/modules/home-manager.nix`
  - `nix/modules/launchd-agent.plist.in`
  - `nix/checks/` (extracting flake check definitions from `flake.nix` into modular Nix files).
  - `nix/harness-permissions.nix`
- All public flake outputs (`homeManagerModules`, `darwinModules`, `lib.harnessPermissions`, `apps.mux-integration-test`, `apps.check-agy-workarounds`, `packages.*`, `checks.*`, `devShells.default`) preserve their exact attribute names and runtime behavior.
- `flake.nix` (`extraAssetFilter`, module imports, check wiring), `AGENTS.md`, and `README.md` point cleanly to the modular `nix/` layout.

## Transition

- Move `nix/{common-options.nix,darwin-module.nix,home-manager-module.nix,launchd-agent.plist.in}` into `nix/modules/{common-options.nix,darwin.nix,home-manager.nix,launchd-agent.plist.in}` using `git mv` and extract check derivations from `flake.nix` into `nix/checks/`.
- Update `flake.nix`, `AGENTS.md`, and `README.md` references to the new `nix/` paths.
- Verify `nix fmt` and `nix flake check` pass cleanly across all module evaluations and checks.
