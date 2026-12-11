---
state: proposed
needs:
  - bundled-cmux-and-tmux-plugins
touches:
  - nix/modules/common-options.nix
  - nix/checks/modules.nix
  - README.md
observed-commit: b784864
---

# Nix module multiplexer plugin wiring and guide

## Observed state

`nix/modules/common-options.nix` exposes no `services.agentelegraph.plugins.multiplexer` options to declare bundled or external multiplexer plugin packages, and `README.md` documents no custom multiplexer plugin configuration or authoring walkthrough.

## Desired state

- `services.agentelegraph.plugins.multiplexer` in `nix/modules/common-options.nix` builds on the shared foundation from [Plugin runtime and config](../../06%20Plugin%20runtime%20and%20config/_0-overview.md) for both `darwinModules` and `homeManagerModules`:
  - `plugins.multiplexer.order`: `types.nullOr (types.listOf types.str)` setting priority order for multiplexer detection.
  - `plugins.multiplexer.fallback`: `types.nullOr (types.enum [ "osc2" "none" ])`.
  - `plugins.multiplexer.syncTitle`: `types.nullOr types.bool`.
  - `plugins.multiplexer.plugins`: `types.attrsOf` using `mkExternalPluginSubmodule` so bundled `cmux`/`tmux` packages or external multiplexer flake packages (such as Zellij, WezTerm, or Kitty) resolve via `lib.getExe` and wire identically.
- Module assertions validate that every alias in `plugins.multiplexer.order` names a known multiplexer plugin.
- `nix/checks/modules.nix` verifies both `home-manager-module-eval` and `darwin-module-eval` with an external multiplexer plugin package configured, confirming `--system-config` and the generated YAML payload.
- `README.md` documents `plugins.multiplexer` YAML configuration, Nix module wiring (including using `nix-flake-bump-cascade` for multi-repo or recurring external plugin flake-input bumps), and a concise custom multiplexer plugin walkthrough (`detect` + `set_title` in one-shot mode, verified with `agentelegraph plugin verify --domain multiplexer`).

## Transition

- Add `services.agentelegraph.plugins.multiplexer` options, alias assertions, and system-config YAML serialization to `nix/modules/common-options.nix`.
- Extend `nix/checks/modules.nix` with dummy `pkgs.writeShellScriptBin` multiplexer plugin tests across both Darwin and Home Manager module evaluations in `nix flake check`.
- Update `README.md` with the `plugins.multiplexer` configuration guide, Nix snippet, and custom multiplexer plugin walkthrough.
