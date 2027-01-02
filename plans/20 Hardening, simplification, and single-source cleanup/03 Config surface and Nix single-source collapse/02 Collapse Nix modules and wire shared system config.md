---
state: implemented
needs:
  - collapse-config-schema-and-multiplexer-contract
  - packaging-dry-buildsrc-split-and-single-version-stamp
touches:
  - nix/modules/common-options.nix
  - nix/modules/common/
  - nix/modules/nixos.nix
  - nix/modules/darwin.nix
  - nix/modules/home-manager.nix
  - dev/flake-module.nix
  - dev/checks/default.nix
  - dev/checks/modules.nix
  - dev/checks/modules/
observed-commit: d4dd0e8
---

# Collapse Nix modules and wire shared system config

## Observed state

`nix/modules/common/` still maintains 17 hand-written `render*` serializers, ~510 lines of Nix `builtins.match` regex validators/assertions duplicated from Go, and ~875 lines of negative Nix tests in `dev/checks/modules/invalid-cases.nix`.
Furthermore, Nix-configured service settings are passed only to `serve` (leaving CLI, hooks, `mcp-proxy`, and `archive` blind to Nix config), `home-manager.nix` omits Linux `systemd.user.services`, `nixos.nix` opens host TCP `7422` even when `tailscale.enabled = true` and lacks `ReadWritePaths` for custom paths under `ProtectSystem = "strict"`, `nix/modules/common/options.nix` restricts `configFile` to `types.path`, and `dev/flake-module.nix` / `dev/checks/default.nix` fail to pass `nixosModule` into `dev/checks/modules.nix`.

## Desired state

- `nix/modules/common/render.nix` uses one recursive `camelCase` → `snake_case` null/empty pruner that maps top-level `host` (`server.host`), `port` (`server.port`), `mcpPath` (`server.mcp_path`), `ttlSeconds` (`sessions.ttl_seconds`, rejecting conflicting `ttlSeconds` + `sessions.ttlSeconds`), and `logLevel` (`logging.level`) alongside structured sections into `mkSystemConfigFile`, while `mkProgramArguments` omits those redundant CLI flags so sparse user overrides in `~/.config/agentelegraph/config.yaml` retain consistent precedence over system YAML across `serve`, CLI, hooks, and `mcp-proxy`.
- `nix/modules/common/{validators,assertions}.nix` and `dev/checks/modules/invalid-cases.nix` rely on build-time `agentelegraph config check --system-config <generated.yaml>` (per [Replace Nix regex validators with build-time config check](../_1-decisions.md#replace-nix-regex-validators-with-build-time-config-check)), retaining only Nix store-path safety assertions (`!(isStorePathStr ...)`).
- Shared Nix system config visibility is wired across all three modules without clobbering sparse user overrides (per [Install shared Nix system config without clobbering user overrides](../_1-decisions.md#install-shared-nix-system-config-without-clobbering-user-overrides)): `nixos.nix` and `darwin.nix` install `environment.etc."agentelegraph/config.yaml".source`, and `home-manager.nix` installs `xdg.configFile."agentelegraph/system.yaml".source`, exports `home.sessionVariables.AGENTELEGRAPH_SYSTEM_CONFIG`, and configures Linux `systemd.user.services.agentelegraph` alongside macOS `launchd.agents.agentelegraph`.
- `nix/modules/common/options.nix` widens `configFile` to `types.either types.path types.str`, `nix/modules/nixos.nix` omits host TCP `leafPort` from `networking.firewall.allowedTCPPorts` when `tailscale.enabled = true` and adds `ReadWritePaths` for configured paths outside `/var/lib/agentelegraph`, and `dev/flake-module.nix` passes `nixosModule = self.nixosModules.agentelegraph` through `dev/checks/default.nix` into `dev/checks/modules.nix`.

### Check

- `nix flake check` passes `home-manager-module-eval`, `darwin-module-eval`, `nixos-module-eval`, and `nspawn-nodes-eval`, validating every generated system YAML with `agentelegraph config check --system-config` and asserting `/etc/agentelegraph/config.yaml`, `AGENTELEGRAPH_SYSTEM_CONFIG`, Linux `systemd.user.services`, `tailscale.enabled` firewall omission, custom `ReadWritePaths`, and store-path rejection.

## Transition

1. Replace `nix/modules/common/render.nix` with one recursive `camelCase` → `snake_case` pruner, map top-level `host`/`port`/`mcpPath`/`ttlSeconds`/`logLevel` into nested YAML keys (asserting no conflict between `ttlSeconds` and `sessions.ttlSeconds`), wrap `mkSystemConfigFile` with build-time `agentelegraph config check --system-config`, and drop those redundant CLI flags from `mkProgramArguments` in `nix/modules/common-options.nix` (retaining `--system-config`, `--config`, and `extraArgs`).
2. Strip duplicated regex helpers from `nix/modules/common/{validators,assertions}.nix` (keeping only store-path checks) and widen `configFile` in `nix/modules/common/options.nix` to `types.either types.path types.str`.
3. Update `nix/modules/nixos.nix`, `nix/modules/darwin.nix`, and `nix/modules/home-manager.nix` for shared system config installation, Linux `systemd.user.services`, `tsnet` firewall omission, and custom `ReadWritePaths`.
4. Pass `nixosModule = self.nixosModules.agentelegraph` from `dev/flake-module.nix` through `dev/checks/default.nix` into `dev/checks/modules.nix`, and collapse `dev/checks/modules/invalid-cases.nix` to store-path checks plus build-time `config check` fixtures.
