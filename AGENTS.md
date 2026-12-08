# Working on this repository

This repository holds `agentelegraph`, a lightweight local Streamable HTTP MCP broker in Rust and SQLite for peer-to-peer messaging across interactive AI coding agent sessions from different vendors.

## Layout

- **`flake.nix`:** root Nix flake wiring packages, apps, plugins, formatter (`treefmt-nix`), dev shell (`agent-skills-nix`), and modular definitions under `nix/`.
- **`nix/`:** modular Nix definitions (`nix/modules/` for Darwin and Home Manager service modules plus the `launchd` plist template, `nix/checks/` for flake checks, and `nix/harness-permissions.nix` for harness allow-list exports).
- **`skills-devshell/`:** isolated sub-flake invoked at runtime by the root dev shell to reconcile `.agents/skills/` without adding skill source inputs to the root `flake.lock`.
- **`tools/`:** declarative multiplexer integration test driver (`tools/agentelegraph-mux-e2e --help`).
- **`handoff.md`:** architectural context and suggested first steps for implementing the broker.

## Hygiene

- Keep public files, commits, and pull requests free of private repository names and local home-directory paths.
- Write one sentence per line in Markdown files.
- Stage new files before running Nix checks, because Nix evaluates only tracked files.

## Checks

There is no hosted CI.

- `nix fmt`: formats Nix files with `nixfmt` via `treefmt-nix`.
- `nix flake check`: verifies formatting and flake outputs.
- `nix run .#mux-integration-test`: runs the declarative multiplexer integration test driver (`tools/agentelegraph-mux-e2e --help`).
- `nix run .#check-agy-workarounds`: runs upstream `agy` workaround retirement canaries (exit `0` still broken, `1` fixed, `2` inconclusive).

## Dev shell

Enter the dev shell with `nix develop` (or `direnv`).
It provides `git` and reconciles the repository's skills into `.agents/skills/` from `skills-devshell/`.
