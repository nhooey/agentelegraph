---
state: proposed
needs:
  - layered-merge-validation
  - broker-backend-selection
touches:
  - nix/common-options.nix
  - nix/darwin-module.nix
  - nix/home-manager-module.nix
  - flake.nix
observed-commit: f78fe5c
---

# Nix module external plugin wiring

## Observed state

`nix/common-options.nix` defines flat service options (`host`, `port`, `mcpPath`, `dbPath`, `ttlSeconds`, `logLevel`, `configFile`, `extraArgs`) and builds `mkProgramArguments` and `mkLaunchdServiceConfig` directly.
Neither `nix/darwin-module.nix` nor `nix/home-manager-module.nix` provides structured `storage` options or a way to pass an external storage plugin flake package to `services.agentelegraph` without hand-coding `/nix/store` paths.

## Desired state

- `services.agentelegraph.storage` in `nix/common-options.nix` mirrors the YAML schema cleanly for both `darwinModules` and `homeManagerModules`:
  - `storage.backend`: `types.nullOr types.str` selecting the active backend alias.
  - `storage.backends`: `types.attrsOf` submodule defining named backends with `kind` (`"sqlite"` or `"external"`), `package` (`types.nullOr types.package`), `command` (`types.nullOr types.str`), `args` (`types.listOf types.str`), `env` (`types.attrsOf types.str`), `timeoutMs` (`types.nullOr types.ints.positive`), `startup` (`types.nullOr (types.enum [ "eager" "lazy" ])`), `restartPolicy` (`types.nullOr (types.enum [ "on-failure" "never" ])`), and `options` (`types.attrsOf types.anything`).
- When `package` is set on an external backend definition (such as an external Datalevin `native-image` flake package `inputs.agentelegraph-datalevin.packages.${system}.default`), the module resolves `command` automatically via `lib.getExe` so users never write `/nix/store` paths by hand.
- Module assertions validate that each `external` backend sets exactly one of `package` or `command` (or resolves `package` when both point consistently) and that `storage.backend`, if non-null, names a known alias (`"sqlite"` or a key in `storage.backends`).
- When `services.agentelegraph.storage` contains any non-null setting, the module serializes the sparse `storage` block with `pkgs.formats.yaml` into a generated store file and passes it via `--system-config <path>` before any user `--config <configFile>` so user sparse overrides remain composable.
- Referenced backend `package` derivations are included in the generated config closure and optionally added to `environment.systemPackages` / `home.packages` alongside `cfg.package`.
- `services.agentelegraph.storage` remains agnostic to whether `cfg.package` is built from Rust, JVM Clojure, GraalVM `native-image` Clojure, or Babashka, and stays scoped to the daemon even if a future JVM or GraalVM Clojure host splits hot-path client hooks onto a separate fast CLI package.
- `evalModuleCheck` in `flake.nix` verifies both `home-manager-module-eval` and `darwin-module-eval` with an external storage plugin package configured, confirming `--system-config` and the generated YAML payload.

## Transition

- Update `nix/common-options.nix` to accept `pkgs` (for `pkgs.formats.yaml`) and add `services.agentelegraph.storage` options, `mkSystemConfigFile`, `mkAssertions`, and `mkBackendPackages`, threading `--system-config` into `mkProgramArguments`.
- Update `nix/darwin-module.nix` and `nix/home-manager-module.nix` to pass `pkgs` to `common-options.nix`, wire `assertions`, and include `cfg.package` plus declared backend packages.
- Extend `evalModuleCheck` in `flake.nix` to test external storage plugin wiring (with a dummy `pkgs.writeShellScriptBin` plugin package) across both Darwin and Home Manager module evaluations in `nix flake check`.
