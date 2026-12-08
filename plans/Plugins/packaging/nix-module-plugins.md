---
state: proposed
needs:
  - layered-merge-validation
  - broker-backend-selection
  - bundled-cmux-and-tmux-plugins
touches:
  - nix/common-options.nix
  - nix/darwin-module.nix
  - nix/home-manager-module.nix
  - flake.nix
observed-commit: a92ea30
---

# Nix module plugin wiring

## Observed state

`nix/common-options.nix` defines flat service options (`host`, `port`, `mcpPath`, `dbPath`, `ttlSeconds`, `logLevel`, `configFile`, `extraArgs`) and builds `mkProgramArguments` and `mkLaunchdServiceConfig` directly.
Neither `nix/darwin-module.nix` nor `nix/home-manager-module.nix` provides structured `plugins` options or a way to pass external storage or multiplexer plugin flake packages to `services.agentelegraph` without hand-coding `/nix/store` paths.

## Desired state

- `services.agentelegraph.plugins` in `nix/common-options.nix` mirrors the unified `plugins:` YAML schema cleanly for both `darwinModules` and `homeManagerModules`:
  - `plugins.storage.backend`: `types.nullOr types.str` selecting the active storage alias.
  - `plugins.storage.backends`: `types.attrsOf` submodule defining named storage backends with `kind` (`"sqlite"` or `"external"`), `package` (`types.nullOr types.package`), `command` (`types.nullOr types.str`), `args` (`types.listOf types.str`), `env` (`types.attrsOf types.str`), `timeoutMs` (`types.nullOr types.ints.positive`), `startup` (`types.nullOr (types.enum [ "eager" "lazy" ])`), `restartPolicy` (`types.nullOr (types.enum [ "on-failure" "never" ])`), and `options` (`types.attrsOf types.anything`).
  - `plugins.multiplexer.order`: `types.nullOr (types.listOf types.str)` setting priority order for multiplexer detection.
  - `plugins.multiplexer.fallback`: `types.nullOr (types.enum [ "osc2" "none" ])`.
  - `plugins.multiplexer.syncTitle`: `types.nullOr types.bool`.
  - `plugins.multiplexer.plugins`: `types.attrsOf` submodule reusing the same external plugin option schema (`package`, `command`, `args`, `env`, `timeoutMs`, `options`) so bundled `cmux`/`tmux` packages or external multiplexer flake packages wire identically.
- When `package` is set on any external plugin definition (such as `inputs.agentelegraph-datalevin.packages.${system}.default` or a multiplexer plugin package), the module resolves `command` automatically via `lib.getExe` so users never write `/nix/store` paths by hand.
- Module assertions validate that each `external` plugin sets `package` or `command` consistently, that `plugins.storage.backend` (if non-null) names a known alias (`"sqlite"` or a key in `plugins.storage.backends`), and that every alias in `plugins.multiplexer.order` names a known multiplexer plugin.
- When `services.agentelegraph.plugins` contains any non-null setting, the module serializes the sparse `plugins` block with `pkgs.formats.yaml` into a generated store file and passes it via `--system-config <path>` before any user `--config <configFile>` so user sparse overrides remain composable.
- Referenced plugin `package` derivations are included in the generated config closure and added to `environment.systemPackages` / `home.packages` alongside `cfg.package`.
- `services.agentelegraph.plugins` remains agnostic to whether `cfg.package` is built from Rust, JVM Clojure, GraalVM `native-image` Clojure, or Babashka, and keeps daemon storage wiring cleanly separated from CLI/hook multiplexer packages.
- `evalModuleCheck` in `flake.nix` verifies both `home-manager-module-eval` and `darwin-module-eval` with both an external storage plugin package and an external multiplexer plugin package configured, confirming `--system-config` and the generated YAML payload.

## Transition

- Update `nix/common-options.nix` to accept `pkgs` (for `pkgs.formats.yaml`) and add `services.agentelegraph.plugins` options, `mkSystemConfigFile`, `mkAssertions`, and `mkPluginPackages`, threading `--system-config` into `mkProgramArguments`.
- Update `nix/darwin-module.nix` and `nix/home-manager-module.nix` to pass `pkgs` to `common-options.nix`, wire `assertions`, and include `cfg.package` plus declared plugin packages.
- Extend `evalModuleCheck` in `flake.nix` to test external storage and multiplexer plugin wiring (with dummy `pkgs.writeShellScriptBin` plugin packages) across both Darwin and Home Manager module evaluations in `nix flake check`.
