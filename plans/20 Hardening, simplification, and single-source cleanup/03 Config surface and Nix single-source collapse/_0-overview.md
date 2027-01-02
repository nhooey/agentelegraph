---
state: implemented
needs:
  - collapse-config-schema-and-multiplexer-contract
  - collapse-nix-modules-and-wire-shared-system-config
  - packaging-dry-buildsrc-split-and-single-version-stamp
---

# Config surface and Nix single-source collapse

Deletes phantom Rust-era plugin and HTTP peer URL abstractions, introduces top-level `multiplexer.*` and `leaf_url`-only peers, collapses Nix serializers and regex validators into single-source validation, installs shared Nix system configuration for CLI/hooks/proxy, and removes Nix packaging and version duplication.

## Desired state

- **Clean configuration schema:** `config/defaults.yaml`, `config/schema.yaml`, Go config models, and CLI flags omit `plugins.*`, `--storage-backend`, `docs/plugin-protocol.md`, and `federation.peers.<id>.url`, expose top-level `multiplexer.{sync_title,fallback}` and required `leaf_url`, compile archive rule globs via `core.CompileGlob`, decode `AGENTELEGRAPH__*` env scalars with schema-informed types, bound `uint64` config fields safely against `int64`/`time.Duration` overflow, and respect empty CLI flag overrides.

```diff
-plugins:
-  storage: { backend: bbolt, backends: { bbolt: { kind: bbolt } } }
-  multiplexer: { sync_title: true, fallback: osc2, order: [tmux], plugins: { tmux: ... } }
+multiplexer:
+  sync_title: true
+  fallback: osc2
 federation:
   peers:
     relay:
-      url: "https://relay.tailnet.ts.net:7337"
       leaf_url: "tls://relay.tailnet.ts.net:7422"
```

- **Single-source Nix modules and shared system config:** `nix/modules/common/render.nix` uses one recursive `camelCase` → `snake_case` pruner mapping top-level `host`, `port`, `mcpPath`, `ttlSeconds`, and `logLevel` into nested system YAML keys (without redundant `serve` CLI flags), build-time `agentelegraph config check --system-config` replaces duplicated Nix regex validators and negative test bloat (keeping only store-path checks in Nix), NixOS and `nix-darwin` install `/etc/agentelegraph/config.yaml`, Home Manager installs `xdg.configFile."agentelegraph/system.yaml"` + `home.sessionVariables.AGENTELEGRAPH_SYSTEM_CONFIG` + Linux `systemd.user.services`, `nix/modules/common/options.nix` accepts `types.either types.path types.str` for `configFile`, `nixos.nix` skips host `leafPort` firewall rules under `tailscale.enabled` and adds `ReadWritePaths` for custom paths, and `dev/flake-module.nix` plus `dev/checks/default.nix` wire `nixosModule`.
- **DRY packaging and single version source:** `nix/go.nix` splits `buildSrc` vs `checkSrc` and exports `tsOmitTags` and `version`, `nix/harness-permissions.nix` derives all three harness lists from one shared command list, `checkAgyWorkaroundsApp` is defined once, and one version constant stamps Go binaries (`-ldflags -X`), plugin packages, and plugin manifests.

### Check

- `nix flake check` passes all Go tests, conformance tests, `golangci-lint`, harness-permissions, plugin-wiring, and NixOS/Darwin/Home Manager/nspawn module derivations (including build-time `agentelegraph config check --system-config`).
- `agentelegraph config print-default` and `agentelegraph config schema` contain `multiplexer`, omit `plugins` and `federation.peers.*.url`, and match `agentelegraph --version` stamped from the single version source.

## Scope boundaries

### Non-Goals

- Runtime `internal/mux` extraction across `hooks`, `launch`, and `session-title` is owned by [02 CLI, config, proxy, and hooks fixes](<../02 CLI, config, proxy, and hooks fixes/_0-overview.md#desired-state>).
- OpenCode TypeScript test wiring and plugin simplification are owned by [04 Go and OpenCode deep simplification](<../04 Go and OpenCode deep simplification/_0-overview.md#desired-state>).
- Long-form user documentation updates outside deleting `docs/plugin-protocol.md` are owned by [05 E2E repair, test coverage, and documentation](<../05 E2E repair, test coverage, and documentation/_0-overview.md#desired-state>).

## Leaves

- [01 Collapse config schema and multiplexer contract](<01 Collapse config schema and multiplexer contract.md>): delete `plugins.*`, `--storage-backend`, `docs/plugin-protocol.md`, and `federation.peers.<id>.url`; add `multiplexer.{sync_title,fallback}`; fix `parseEnvScalarOrYAML`, `flags.go`, `uint64` bounds, and secret-validation boilerplate.
- [02 Collapse Nix modules and wire shared system config](<02 Collapse Nix modules and wire shared system config.md>): recursive `render.nix`, build-time `config check`, shared `/etc/agentelegraph/config.yaml` and Home Manager `AGENTELEGRAPH_SYSTEM_CONFIG` + `systemd.user.services`, NixOS firewall/`ReadWritePaths`/`configFile` fixes, and `nixosModule` check wiring.
- [03 Packaging DRY buildSrc split and single version stamp](<03 Packaging DRY buildSrc split and single version stamp.md>): `nix/go.nix` `buildSrc` vs `checkSrc`, `nix/harness-permissions.nix` deduplication, `checkAgyWorkaroundsApp` deduplication, and single-source version stamping.
