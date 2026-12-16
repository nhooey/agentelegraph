# Working on this repository

This repository holds `agentelegraph`, a lightweight local Streamable HTTP MCP broker in Rust and SQLite for peer-to-peer messaging across interactive AI coding agent sessions from different vendors.

## Layout

- **`flake.nix`:** root Nix flake wiring packages, apps, plugins, modular definitions under `nix/`, and the `dev/` partition (checks in `dev/checks/`, formatter via `treefmt-nix`, and dev shell via `numtide/devshell`).
- **`nix/`:** modular Nix definitions (`nix/modules/` for Darwin and Home Manager service modules plus the `launchd` plist template, `nix/crane.nix` for Rust builds, and `nix/harness-permissions.nix` for harness allow-list exports).
- **`plugins/`:** harness plugins under `plugins/antigravity/`, `plugins/claude/`, `plugins/codex/`, and `plugins/opencode/`.
- **`.agents/skills.yaml`:** project AI skill manifest reconciled into `.agents/skills/` via `agent-skills-nix`.
- **`src/bin/mux_e2e/`:** declarative multiplexer integration test driver (`agentelegraph-mux-e2e --help`).

## Hygiene

- Keep public files, commits, and pull requests free of private repository names and local home-directory paths.
- Write one sentence per line in Markdown files.
- Stage new files before running Nix checks, because Nix evaluates only tracked files.

## Checks

There is no hosted CI.

- `nix fmt`: formats Nix files with `nixfmt` via `treefmt-nix`.
- `nix flake check`: verifies formatting and flake outputs.
- `nix run .#mux-integration-test`: runs the declarative multiplexer integration test driver (`agentelegraph-mux-e2e --help`).
- `nix run .#check-agy-workarounds`: runs upstream `agy` workaround retirement canaries (exit `0` still broken, `1` fixed, `2` inconclusive).

## Dev shell

Enter the dev shell with `nix develop` (or `direnv`).
Project AI skills are declared in `.agents/skills.yaml` and reconciled into `.agents/skills/` by `direnv` (or manually with `nix run github:nhooey/agent-skills-nix#reconcile`).
