---
state: implemented
needs: [shared-skill-and-manifests]
touches: [flake.nix, flake.lock]
observed-commit: 815150a
---

# Agent plugins Nix outputs

## Observed state

`flake.nix` builds only the `agentelegraph` Rust binary, `homeManagerModules`, `darwinModules`, and `apps.integration-test`; it has no `agent-plugins-nix` input and exports no per-runtime plugin packages.

## Desired state

- `flake.nix` declares `agent-plugins-nix` (`github:nhooey/agent-plugins-nix`) following `nixpkgs`, `flake-parts`, and `treefmt-nix`.
- `flake.nix` imports all four `agent-plugins-nix` `flakeModules`: `claudePlugin`, `antigravityPlugin`, `codexPlugin`, and `openCodePlugin`.
- `perSystem` exports `packages.plugin` (Claude Code), `packages.antigravity-plugin`, `packages.codex-plugin`, and `packages.opencode-plugin`, each with `postPatch` copying `skills/agentelegraph/SKILL.md` into the bundle and substituting `agentelegraph hook` with `${pkgs.lib.getExe agentelegraph} hook`.
- `claudePlugin.include` explicitly includes `.claude-plugin/plugin.json`, `.mcp.json`, `hooks`, and `skills`.
- `nix fmt` and `nix flake check` evaluate and build all four plugin derivations cleanly.

## Transition

- Add `agent-plugins-nix` to `flake.nix` inputs and run `nix flake update agent-plugins-nix`.
- Import and configure `claudePlugin`, `antigravityPlugin`, `codexPlugin`, and `openCodePlugin` in `flake.nix`.
- Add the four plugin packages to `checks` in `perSystem` and verify `nix fmt && nix flake check` passes.
