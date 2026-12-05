---
state: implemented
needs: [shared-skill-and-manifests]
touches: [.claude-plugin/marketplace.json, src/setup/, src/main.rs, README.md]
observed-commit: 815150a
---

# Non-Nix setup command

## Observed state

Users outside Nix must manually configure each AI CLI and hand-edit `nix/launchd-agent.plist.in` to run `agentelegraph` and its plugins.

## Desired state

- `.claude-plugin/marketplace.json` at the repository root exposes `plugins/claude/` for `claude plugin marketplace add` / `claude plugin install`.
- `agentelegraph setup` supports `--dry-run`, `--clients <claude,agy,codex,opencode>`, and `--service`, embedding the plugin, skill, and `launchd` plist assets at compile time.
- `agentelegraph setup` substitutes `std::env::current_exe()` into generated `launchd` plists and hook commands, detects installed CLIs on `PATH`, and refuses to overwrite files symlinked into `/nix/store`.
- `README.md` documents both the Nix (`agent-plugins-nix` / `agent-plugins-nixpkgs`) and non-Nix (`agentelegraph setup` / native CLI) install paths.
- Unit tests cover `--dry-run`, `/nix/store` symlink refusal, and plist rendering.

## Transition

- Add `.claude-plugin/marketplace.json` pointing to `plugins/claude/`.
- Implement `src/setup/mod.rs` and wire `agentelegraph setup` into `src/main.rs`.
- Add unit tests in `src/setup/mod.rs` and document Nix and non-Nix installation in `README.md`.
