# Agent plugins plan

This plan packages `agentelegraph` as first-party plugins for Claude Code, Antigravity, Codex, and OpenCode through `agent-plugins-nix`, with session-name parity hooks and a non-Nix setup path.

## Domain grouping

- **Hooks:** Rust subcommands (`agentelegraph hook ...`) enforcing that each agent registers with its native session name.
- **Plugin sources:** One shared `SKILL.md` plus vendor-native plugin manifests and the OpenCode TypeScript plugin.
- **Packaging:** `agent-plugins-nix` flake-module outputs in `flake.nix` (store-pinned for Nix) and a non-Nix `.claude-plugin/marketplace.json` + `agentelegraph setup` installer.
