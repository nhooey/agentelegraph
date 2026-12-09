---
state: proposed
needs:
  - layered-merge-validation
touches:
  - nix/modules/common-options.nix
  - nix/modules/darwin.nix
  - nix/modules/home-manager.nix
  - nix/checks/modules.nix
observed-commit: b784864
---

# Base Nix module plugin wiring

## Observed state

`nix/modules/common-options.nix` defines flat service options (`host`, `port`, `mcpPath`, `dbPath`, `ttlSeconds`, `logLevel`, `configFile`, `extraArgs`) and builds `mkProgramArguments` and `mkLaunchdServiceConfig` directly.
Neither `nix/modules/darwin.nix` nor `nix/modules/home-manager.nix` provides structured `services.agentelegraph.plugins` options, `pkgs.formats.yaml` `--system-config` generation, or a way to declare external plugin flake packages without hand-coding `/nix/store` paths.

## Desired state

- `nix/modules/common-options.nix` accepts `pkgs` (for `pkgs.formats.yaml`) and exposes the shared `services.agentelegraph.plugins` foundation reused by both `darwinModules` and `homeManagerModules`:
  - A reusable external-plugin submodule helper (`mkExternalPluginSubmodule`) defining `package` (`types.nullOr types.package`), `command` (`types.nullOr types.str`), `args` (`types.listOf types.str`), `env` (`types.attrsOf types.str`), `timeoutMs` (`types.nullOr types.ints.positive`), `startup` (`types.nullOr (types.enum [ "eager" "lazy" ])`), `restartPolicy` (`types.nullOr (types.enum [ "on-failure" "never" ])`), and `options` (`types.attrsOf types.anything`).
  - Automatic `command` resolution via `lib.getExe` whenever `package` is set so users never write `/nix/store` paths by hand.
  - `mkSystemConfigFile`: when `services.agentelegraph.plugins` contains any non-null setting, serializes the sparse `plugins` block with `pkgs.formats.yaml` into a generated store file and threads `--system-config <path>` into `mkProgramArguments` before any user `--config <configFile>` so user sparse overrides remain composable.
  - `mkPluginPackages`: collects referenced plugin `package` derivations so `nix/modules/darwin.nix` and `nix/modules/home-manager.nix` include them in `environment.systemPackages` / `home.packages` alongside `cfg.package`.
  - `mkAssertions`: base assertion plumbing validating that each external plugin sets `package` or `command` consistently, ready for domain-specific alias assertions in [Multiplexer plugins](../../06%20Multiplexer%20plugins/_0-overview.md) and [Storage plugins](../../07%20Storage%20plugins/_0-overview.md).
- `services.agentelegraph.plugins` remains agnostic to whether `cfg.package` is built from Rust, JVM Clojure, GraalVM `native-image` Clojure, or Babashka.
- `flake.nix` keeps `devShells.default` free of `self.packages` and `craneLib.devShell { checks = self.checks.${system}; }` (exposing plugin packages in `packages.*`, `apps.*`, `checks.*`, and Nix module package lists rather than `devShells.default`), and recurring multi-repo flake-input bumps across external plugin flakes run through `nix-flake-bump-cascade`.
- `nix/checks/modules.nix` verifies both `home-manager-module-eval` and `darwin-module-eval` with the `pkgs`-threaded options and `--system-config` scaffolding.

## Transition

- Update `nix/modules/common-options.nix` to accept `pkgs` and implement `mkExternalPluginSubmodule`, `mkSystemConfigFile`, `mkAssertions`, and `mkPluginPackages`, threading `--system-config` into `mkProgramArguments`.
- Update `nix/modules/darwin.nix` and `nix/modules/home-manager.nix` to pass `pkgs` to `common-options.nix`, wire `assertions`, and include `cfg.package` plus declared plugin packages.
- Update `nix/checks/modules.nix` so both Darwin and Home Manager module evaluation checks pass under `nix flake check`.
