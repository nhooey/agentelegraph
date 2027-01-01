---
state: implemented
needs:
  - live-grok-binary-smoke-gate
  - grok-lifecycle-hooks-and-title-parity
touches:
  - nix/harness-permissions.nix
  - flake.nix
  - dev/checks/harness-permissions.nix
  - dev/checks/default.nix
  - internal/muxe2e/reconcile.go
  - cmd/agentelegraph-live-test/runner.go
  - docs/harnesses.md
  - docs/cli-and-mcp.md
  - README.md
observed-commit: 6d483eb
---

# Grok Nix permissions packaging and E2E

## Observed state

`nix/harness-permissions.nix` exports allow lists only for `antigravity` and `claude`, `flake.nix` exports Nix plugin packages only for the original four harnesses, and `grok` lacks Phase 2 Nix check coverage and updated Phase 2 hook/title-sync rows in `README.md` and `docs/harnesses.md`.

## Desired state

- `nix/harness-permissions.nix` exports `grok.allow` matching the smoke-verified Grok `[permission].allow` syntax (`MCPTool(agentelegraph__*)` and `Bash(agentelegraph <subcmd> *)` across all 16 read/write broker CLI subcommands).
- `flake.nix` exports `packages.<system>.grok-plugin` bundling `plugins/grok/` (root `plugin.json` with `mcpServers`/`hooks` overrides, binary-patched `mcp.json`, binary-patched `hooks.json`, and shared `SKILL.md`) via `pkgs.runCommand` (or `agent-plugins-nix.flakeModules.grokPlugin` if available upstream).
- `nix flake check` validates `grok-plugin` build integrity and `harnessPermissions.grok.allow` evaluation cleanly.
- `README.md` and `docs/harnesses.md` reflect Grok's landed Phase 2 hook-enforced title sync, Nix `grok-plugin` package, and `grok.allow` permissions, and manual live verification confirms `agentelegraph-mux-e2e` and `agentelegraph-live-test --agents claude,grok --test-continue` pass against an installed `grok` binary.

### Check

- `nix flake check` passes cleanly after staging all Nix and doc edits.
- `nix build .#grok-plugin` produces a store tree containing root `plugin.json`, binary-rewritten `mcp.json` and `hooks.json`, and `skills/agentelegraph/SKILL.md` that passes `grok plugin validate`.
- Live run of `agentelegraph-live-test --agents claude,grok --test-continue` (when `grok` is installed on the host) completes both the relay ring and `--continue` session resume.

## Transition

1. Add `grok.allow` to `nix/harness-permissions.nix` using the exact rule format validated by `grok inspect` during `live-grok-binary-smoke-gate`.
2. Add `packages.<system>.grok-plugin` in `flake.nix` (and wire any check assertions in `dev/checks/` so `nix flake check` verifies the plugin bundle and permissions).
3. Update `README.md` and `docs/harnesses.md` to promote Grok's title-sync, hooks, and Nix plugin packaging status, then run `nix fmt` and `nix flake check`.
4. Smoke-test `agentelegraph-live-test --agents claude,grok --test-continue` and `agentelegraph-mux-e2e` on a host with `grok` installed.
